use super::*;
use crate::convert::profiles::{convert_vehicle_profiles, select_passenger_vtypes};
use crate::convert::topology::{
    TopologyConvertOptions, convert_network_topology_with_tll_and_profiles,
};
use crate::output::model::{Centerline, SpatialEdge};
use crate::source::verify::prepare_verified_lust_inputs;
use crate::sumo::{parse_sumo_network_xml, parse_tll_static_xml, parse_vtypes_xml};

#[test]
#[ignore = "requires pinned LUST_SOURCE_DIR"]
fn pinned_signal_components_recover_through_executable_emission() {
    let dir = std::env::var_os("LUST_SOURCE_DIR").expect("pinned LuST source");
    let files = prepare_verified_lust_inputs(std::path::Path::new(&dir)).unwrap();
    let net = parse_sumo_network_xml(files.net_xml()).unwrap();
    let tll = parse_tll_static_xml(files.tll_xml()).unwrap();
    let vt = parse_vtypes_xml(files.vtypes_xml()).unwrap();
    let profiles = convert_vehicle_profiles(&select_passenger_vtypes(&vt).unwrap()).unwrap();
    let options = TopologyConvertOptions {
        require_lust_location_anchors: true,
        emit_infeasibility_report: true,
        ..Default::default()
    };
    let (survey, obs) = observe::capture(|| {
        convert_network_topology_with_tll_and_profiles(
            &net,
            &tll,
            &profiles,
            &options,
            files.report_source().clone(),
        )
    });
    assert_eq!(survey.unwrap().infeasibility_report.unwrap().total(), 8_230);
    let traffic = obs.traffic.unwrap();
    let spatial = SpatialPackage {
        frame_id: LUST_FRAME_ID.into(),
        format_version: "1",
        edges: obs
            .edges
            .into_iter()
            .zip(obs.inputs)
            .map(|((id, _), input)| SpatialEdge {
                traffic_edge_id: id,
                centerline: Centerline {
                    points: input.points,
                },
                source_end_before_weld: None,
            })
            .collect(),
    };
    let curves = spatial
        .edges
        .iter()
        .map(|e| (e.traffic_edge_id.as_str(), e))
        .collect();
    let approaches = traffic
        .maneuver_paths
        .iter()
        .flat_map(|p| [p.entry_edge_id.as_str(), p.exit_edge_id.as_str()])
        .collect();
    let clamps = geom::boundary_clamps(&traffic, &curves).unwrap();
    let keys = path_keys(&traffic).unwrap();
    let geometry = EdgeGeometry {
        curves: &curves,
        approaches: &approaches,
        clamps: &clamps,
        keys: &keys,
        pinned_layout: false,
    };
    let internal = traffic
        .lane_graph
        .edges
        .iter()
        .filter(|e| e.road.is_none())
        .map(|e| e.id.clone())
        .collect();
    let host = super::super::s1::small_observation()
        .traffic
        .unwrap()
        .vehicle_profiles;
    let test_profiles = |part: &mut TrafficPackage| {
        for p in &mut part.vehicle_profiles {
            p.geometry = host.iter().find(|v| v.id == p.id).unwrap().geometry;
        }
    };
    let run = |part: &TrafficPackage| {
        compile_graph(
            part,
            geometry,
            None,
            &[],
            &RecoveryMode::Network,
            &internal,
            &Arrivals::default(),
        )
        .map(|(a, _)| a)
    };
    for (seed, counts) in [
        ("sumo::-16502_0_0", [4, 12, 4, 4, 1, 2]),
        ("sumo::-28860_3_0", [8, 21, 6, 8, 3, 4]),
    ] {
        let c = Component::discover(&traffic, geometry, seed).unwrap();
        assert_eq!(c.failed, BTreeSet::from([seed]));
        let mut part = c.clip(&traffic);
        assert_eq!(part.signals.controllers.len(), 1);
        assert_eq!(
            [
                part.maneuver_paths.len(),
                part.lane_graph.edges.len(),
                part.signals.stop_lines.len(),
                part.signals.maneuver_gates.len(),
                part.signals.groups.len(),
                part.signals.controllers[0].phases.len()
            ],
            counts
        );
        let error = run(&part).unwrap_err().to_string();
        assert!(
            error.contains("sumo:passenger1") && error.contains("vehicle geometry"),
            "{error}"
        );
        test_profiles(&mut part);
        let a = run(&part).unwrap();
        let evidence = &a.geometry_recovery[seed];
        assert_eq!(
            evidence.compiled_length_mm,
            if counts[0] == 4 { 3_630 } else { 16_094 }
        );
        assert_eq!(
            evidence.source_length_m,
            if counts[0] == 4 { 3.64 } else { 16.18 }
        );
        let evidence = serde_json::to_value(evidence).unwrap();
        for direction in ["curve_to_source_estimate_m", "source_to_curve_estimate_m"] {
            assert!(
                evidence["candidateFitM"][direction].as_f64().unwrap()
                    <= evidence["referenceFitM"][direction].as_f64().unwrap()
            );
            assert!(
                evidence["absoluteFitM"][direction]
                    .as_f64()
                    .unwrap()
                    .is_finite()
            );
        }
        assert!(!a.network_lfca.is_empty());
        assert_eq!(a.network_lfca, run(&part).unwrap().network_lfca);
        // 独立交付该路网时，正式入口自行计算分量和边界切向。
        let local = SpatialPackage {
            frame_id: LUST_FRAME_ID.into(),
            format_version: "1",
            edges: part
                .lane_graph
                .edges
                .iter()
                .map(|e| (*curves[e.id.as_str()]).clone())
                .collect(),
        };
        let (local_result, _) =
            compile_with_arrivals(&part, &local, &internal, &Arrivals::default(), false).unwrap();
        assert_eq!(local_result.counts, a.counts);
        assert_eq!(
            local_result.network_lfca,
            compile_with_arrivals(&part, &local, &internal, &Arrivals::default(), false)
                .unwrap()
                .0
                .network_lfca
        );
    }
    let err = compile_with_arrivals(&traffic, &spatial, &internal, &Arrivals::default(), false)
        .err()
        .unwrap()
        .to_string();
    assert!(
        err.contains("sumo::-1000_2_0")
            && err.contains("span 2/2")
            && err.contains("4 paths, 9 edges, 5 failed")
            && err.contains("sumo:-32592#0_0")
            && err.contains("sumo::-29388_3_0"),
        "{err}"
    );
    for (a, b) in [
        ("sumo:--32668#0_0", "sumo::-19726_1_0"),
        ("sumo:-32668#0_0", "sumo::-25490_3_0"),
        ("sumo::-8018_0_1", "sumo:-32770#1_1"),
    ] {
        let path = traffic
            .maneuver_paths
            .iter()
            .find(|p| {
                path_edges(p)
                    .collect::<Vec<_>>()
                    .windows(2)
                    .any(|pair| pair == [a, b])
            })
            .unwrap();
        let mut part = super::super::s1::clip_paths(&traffic, HashSet::from([path.id.as_str()]));
        test_profiles(&mut part);
        let error = run(&part).unwrap_err().to_string();
        assert!(error.contains("DirectionDiscontinuity"), "{error}");
    }
}

#[test]
fn executable_xml_recovers_turn_and_preserves_the_arrival_cut() {
    use crate::convert::topology::convert_static_from_xml_with_due_and_source;
    const NET: &str = include_str!("../../../../tests/fixtures/minimal/recoverable-turn.net.xml");
    const PROFILES: &str = include_str!("../../../../tests/fixtures/minimal/vtypes.add.xml");
    const SIGNAL: &str = r#"<additional><tlLogic id="J" type="static" programID="1" offset="0"><phase duration="31" state="G"/><phase duration="4" state="r"/></tlLogic></additional>"#;
    const DUE: &str = r#"<routes><vehicle id="turn" type="passenger1" depart="28800" departPos="random" arrivalPos="random"><route edges="in out"/></vehicle></routes>"#;
    let run = |survey| {
        convert_static_from_xml_with_due_and_source(
            NET,
            SIGNAL,
            PROFILES,
            [DUE, "<routes/>", "<routes/>"],
            &TopologyConvertOptions {
                emit_infeasibility_report: survey,
                ..Default::default()
            },
            geom::ReportSource::unverified_unknown(),
        )
    };
    let original = run(true).unwrap();
    assert_eq!(original.topology.infeasibility_report.unwrap().total(), 1);
    assert!(original.topology.network_lfca.is_empty());
    let result = run(false).unwrap();
    assert_eq!(
        result.topology.geometry_recovery.keys().collect::<Vec<_>>(),
        ["sumo::J_0_0"]
    );
    assert_eq!(result.topology.counts.maneuver_gates, 1);
    assert_eq!(result.topology.counts.lane_edges, 4);
    assert_eq!(result.population_record_count, 1);
    assert!(!result.topology.network_lfca.is_empty());
    let revision =
        crate::convert::routes::compiled::checked_revision(&result.topology.network_lfca).unwrap();
    let manifest = crate::output::pipeline::build_manifest_toml(&result, false).unwrap();
    let routes =
        crate::read_route_catalog(&revision, &manifest, result.routes_toml.as_ref().unwrap())
            .unwrap();
    assert_eq!(routes.len(), 1);
}
