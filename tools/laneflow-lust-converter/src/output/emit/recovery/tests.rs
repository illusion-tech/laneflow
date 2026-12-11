use super::*;
use crate::config::Delivery;
use crate::convert::profiles::VehicleProfiles;
use crate::convert::topology::{
    TopologyConvertOptions, convert_network_topology_with_tll_and_profiles,
};
use crate::output::model::{Centerline, SpatialEdge};
use crate::source::verify::prepare_verified_lust_inputs;
use crate::sumo::{parse_sumo_network_xml, parse_tll_static_xml};

mod paired;
mod shape;
mod strict;

#[test]
fn arrival_qualification_includes_the_native_siblings_spatial_neighbors() {
    use crate::config::SourceShapeRecovery;
    use crate::convert::{
        arrival::cut_key, routes::compiled, topology::convert_static_from_inputs,
    };

    // C_0 的中点切分需要修复。兄弟车道 C_1 原生超差，D_0 与它相距
    // 3.75 m，未同属任何机动。D_0 末端急折，须以显式资格恢复。
    // 固定 E_0 只邻近 D_0，切点候选与复原对照都要读回这一对。
    let xml = r#"<net version="0.27"><location netOffset="-285448.66,-5492398.13" convBoundary="0.00,0.00,13613.76,11455.04"/>
        <edge id="A" from="X" to="J"><lane id="A_0" index="0" speed="3" length="120" shape="7983.332782155,9636.914939965 8004.526911286,9518.801397599"/></edge>
        <edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" speed="3" length="5" shape="8004.526911286,9518.801397599 8005.41,9513.88"/></edge>
        <edge id="C" from="J" to="Z">
            <lane id="C_0" index="0" speed="3" length="27.79" shape="8005.41,9513.88 8010.87,9486.63"/>
            <lane id="C_1" index="1" speed="3" length="60" shape="8020,9514 8020,9484 8030,9456"/>
        </edge>
        <edge id="D" from="S" to="N"><lane id="D_0" index="0" speed="3" length="20" shape="8023.75,9512 8023.75,9494 8025.35,9492.8"/></edge>
        <edge id="E" from="H" to="I"><lane id="E_0" index="0" speed="3" length="11" shape="8027.50,9510 8027.50,9499"/></edge>
        <junction id="X" type="dead_end" incLanes="" intLanes=""/>
        <junction id="J" type="priority" incLanes="A_0" intLanes=":J_0_0"/>
        <junction id="Z" type="dead_end" incLanes="C_0 C_1" intLanes=""/>
        <junction id="S" type="dead_end" incLanes="" intLanes=""/>
        <junction id="N" type="dead_end" incLanes="D_0" intLanes=""/>
        <junction id="H" type="dead_end" incLanes="" intLanes=""/>
        <junction id="I" type="dead_end" incLanes="E_0" intLanes=""/>
        <connection from="A" to="C" fromLane="0" toLane="0" via=":J_0_0"/>
        <connection from=":J_0" to="C" fromLane="0" toLane="0"/>
    </net>"#;
    let due = r#"<routes><vehicle id="h66789c1:1" type="passenger1" depart="28800" departPos="random" arrivalPos="random"><route edges="C"/></vehicle></routes>"#;
    let profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../../tests/fixtures/minimal/vtypes.add.xml"
    ))
    .unwrap();
    let result = convert_static_from_inputs(
        xml,
        "<additional/>",
        &profiles,
        [due, "<routes/>", "<routes/>"],
        &TopologyConvertOptions {
            direction_profile: GeometryDirectionProfile::Compact5Deg,
            source_shape_recovery: SourceShapeRecovery::Within50Cm,
            ..Default::default()
        },
        geom::ReportSource::unverified_unknown(),
    )
    .unwrap()
    .topology;
    assert!(matches!(
        result.geometry_recovery["sumo:C_0"].measurement,
        crate::output::report::RecoveryMeasurement::Arrival { .. }
    ));
    let sibling = result.geometry_recovery["sumo:C_1"]
        .shape_readback
        .as_ref()
        .unwrap();
    assert!(sibling.native_rejection.as_ref().unwrap().lower_m > 0.75);
    assert!(sibling.neighbors["sumo:D_0"].meetings.is_empty());
    let next = result.geometry_recovery["sumo:D_0"]
        .shape_readback
        .as_ref()
        .unwrap();
    assert!(next.native_rejection.is_none());
    assert!(matches!(
        &result.geometry_recovery["sumo:D_0"].measurement,
        crate::output::report::RecoveryMeasurement::Curve(obs) if obs.source_deviation.is_some()
    ));
    let fixed = &next.neighbors["sumo:E_0"];
    assert!(fixed.meetings.is_empty());
    assert!(fixed.source_clearance_m > 0. && fixed.published_clearance_m > 0.);
    assert!(!result.geometry_recovery.contains_key("sumo:E_0"));
    let revision = compiled::checked_revision(&result.network_lfca).unwrap();
    for lane in ["C_0", "C_1"] {
        assert!(compiled::edge_ordinal(&revision, &cut_key(lane, 13_895)).is_some());
    }
}

#[test]
#[ignore = "requires pinned LUST_SOURCE_DIR"]
fn pinned_signal_components_recover_through_executable_emission() {
    let dir = std::env::var_os("LUST_SOURCE_DIR").expect("pinned LuST source");
    let files = prepare_verified_lust_inputs(std::path::Path::new(&dir)).unwrap();
    let net = parse_sumo_network_xml(files.net_xml()).unwrap();
    let tll = parse_tll_static_xml(files.tll_xml()).unwrap();
    let profiles = VehicleProfiles::read_verified(files.source(), Delivery::Diagnostic).unwrap();
    let options = TopologyConvertOptions {
        require_lust_location_anchors: true,
        emit_infeasibility_report: true,
        ..Default::default()
    };
    let (survey, obs) = observe::capture(|| {
        convert_network_topology_with_tll_and_profiles(
            &net,
            &tll,
            profiles.rows(),
            &options,
            files.report_source().clone(),
        )
    });
    assert_eq!(survey.unwrap().infeasibility_report.unwrap().total(), 8_230);
    let mut traffic = obs.traffic.unwrap();
    let executable = VehicleProfiles::read_verified(files.source(), Delivery::Executable).unwrap();
    traffic.vehicle_profiles = executable.rows().to_vec();
    let spatial = SpatialPackage {
        frame_id: LUST_FRAME_ID.into(),
        format_version: "1",
        edges: obs
            .edges
            .into_iter()
            .zip(obs.inputs)
            .map(|((id, _), input)| SpatialEdge {
                source_end_before_weld: obs.welded_source_ends.get(&id).copied(),
                traffic_edge_id: id,
                centerline: Centerline {
                    points: input.points,
                },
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
        mapping_neighbors: None,
        native: None,
        full_traffic: &traffic,
        requests: None,
        enable_shape: false,
        arrival_programs: None,
        curves: &curves,
        approaches: &approaches,
        clamps: &clamps,
        keys: &keys,
        pinned_layout: false,
        direction: GeometryDirectionProfile::Balanced2Deg,
    };
    let internal = traffic
        .lane_graph
        .edges
        .iter()
        .filter(|e| e.road.is_none())
        .map(|e| e.id.clone())
        .collect();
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
        let part = c.clip(&traffic);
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
        let (local_result, _) = compile_with_arrivals(
            &part,
            &local,
            &internal,
            &Arrivals::default(),
            false,
            GeometryDirectionProfile::Balanced2Deg,
            None,
        )
        .unwrap();
        assert_eq!(local_result.counts, a.counts);
        assert_eq!(
            local_result.network_lfca,
            compile_with_arrivals(
                &part,
                &local,
                &internal,
                &Arrivals::default(),
                false,
                GeometryDirectionProfile::Balanced2Deg,
                None,
            )
            .unwrap()
            .0
            .network_lfca
        );
    }
    let fixed_geometry = EdgeGeometry {
        pinned_layout: true,
        ..geometry
    };
    check_mixed_signal_approach(&traffic, fixed_geometry);
    {
        use crate::convert::population::{is_population_candidate, select_population};
        use crate::source::{PINNED_SOURCE_FILES, read_verified};
        use crate::sumo::parse_due_routes_xml_filtered;
        let mut vehicles = Vec::new();
        for (index, file) in PINNED_SOURCE_FILES
            .iter()
            .filter(|f| f.relative_path.contains("DUERoutes/"))
            .enumerate()
        {
            let xml = read_verified(files.source(), file.relative_path).unwrap();
            vehicles.extend(
                parse_due_routes_xml_filtered(&xml, index as u8, is_population_candidate).unwrap(),
            );
        }
        let arrivals =
            Arrivals::from_population(&net, &select_population(&vehicles, true).unwrap()).unwrap();
        check_source_arrival_components(&traffic, fixed_geometry, &internal, &arrivals);
        check_independent_sibling_users(&traffic, fixed_geometry, &internal, &arrivals);
        check_source_angle_component(&traffic, fixed_geometry, &internal, &arrivals);
        check_source_bearing_component(&traffic, fixed_geometry, &internal, &arrivals);
        check_arrival_corner_component(&traffic, fixed_geometry, &internal, &arrivals);
        check_arrival_fillet_users(&traffic, fixed_geometry, &internal, &arrivals);
    }
    for (pair, paths, controllers, needs_biarc) in [
        (["sumo::-16136_4_0", "sumo::-16136_4_1"], 9, 1, false),
        (["sumo::-10666_5_0", "sumo::-10666_8_0"], 1, 0, true),
        (["sumo::-13682_7_0", "sumo::-13682_8_0"], 1, 0, false),
        (["sumo::-6418_11_0", "sumo::-6418_3_0"], 1, 0, false),
    ] {
        let component = Component::discover(&traffic, fixed_geometry, pair[1]).unwrap();
        assert_eq!(component.failed, BTreeSet::from(pair));
        let part = component.clip(&traffic);
        assert_eq!(part.maneuver_paths.len(), paths);
        assert_eq!(part.signals.controllers.len(), controllers);
        let (artifacts, _) = compile_graph(
            &part,
            fixed_geometry,
            None,
            &[],
            &RecoveryMode::Network,
            &internal,
            &Arrivals::default(),
        )
        .unwrap();
        assert!(
            artifacts
                .geometry_recovery
                .keys()
                .map(String::as_str)
                .eq(pair)
        );
        let first = serde_json::to_value(&artifacts.geometry_recovery[pair[0]]).unwrap();
        assert_eq!(first.get("tangentBiarc").is_some(), needs_biarc);
        crate::convert::routes::compiled::checked_revision(&artifacts.network_lfca).unwrap();
    }
    for (seed, length_mm, local_segments, refit_segments) in [
        ("sumo::-10046_0_0", Some(5_577), None, None),
        ("sumo::-16484_0_0", Some(4_061), None, None),
        ("sumo::-10246_2_0", Some(5_460), Some(15), None),
        ("sumo::-22374_4_0", Some(5_179), Some(12), None),
        ("sumo::-29582_4_0", Some(5_381), None, Some(21)),
        ("sumo::-11478_7_0", Some(5_472), None, Some(15)),
        ("sumo::-1008_5_0", None, None, None),
    ] {
        let component = Component::discover(&traffic, fixed_geometry, seed).unwrap();
        assert_eq!(component.failed, BTreeSet::from([seed]));
        let part = component.clip(&traffic);
        assert_eq!(
            (part.maneuver_paths.len(), part.lane_graph.edges.len()),
            (1, 3)
        );
        assert!(part.signals.controllers.is_empty());
        let compiled = compile_graph(
            &part,
            fixed_geometry,
            None,
            &[],
            &RecoveryMode::Network,
            &internal,
            &Arrivals::default(),
        )
        .map(|(artifacts, _)| artifacts);
        if let Some(length) = length_mm {
            let artifacts = compiled.unwrap();
            let evidence = &artifacts.geometry_recovery[seed];
            assert_eq!(evidence.compiled_length_mm, length);
            let report = serde_json::to_value(evidence).unwrap();
            assert!(report["retainedReferenceKnot"].as_u64().is_some());
            assert_eq!(report["localSampling"]["segments"].as_u64(), local_segments);
            assert_eq!(report["localRefit"]["segments"].as_u64(), refit_segments);
            for direction in ["curve_to_source_estimate_m", "source_to_curve_estimate_m"] {
                assert!(
                    report["candidateFitM"][direction].as_f64().unwrap()
                        <= report["referenceFitM"][direction].as_f64().unwrap()
                );
            }
            crate::convert::routes::compiled::checked_revision(&artifacts.network_lfca).unwrap();
        } else {
            let err = compiled.unwrap_err().to_string();
            assert!(err.contains(seed) && err.contains("no qualified"), "{err}");
        }
        if seed == "sumo::-10046_0_0" {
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
            let external = "sumo:-32414#2_0";
            let clipped_curves = local
                .edges
                .iter()
                .map(|e| (e.traffic_edge_id.as_str(), e))
                .collect();
            let clipped = geom::boundary_clamps(&part, &clipped_curves).unwrap();
            assert_ne!(
                (clamps.at_start(external), clamps.at_finish(external)),
                (clipped.at_start(external), clipped.at_finish(external))
            );
            let err = compile_with_arrivals(
                &part,
                &local,
                &internal,
                &Arrivals::default(),
                true,
                GeometryDirectionProfile::Balanced2Deg,
                None,
            )
            .err()
            .expect("cropping removes a boundary direction")
            .to_string();
            assert!(err.contains(external) && err.contains("2 failed"), "{err}");
        }
    }
    let err = compile_with_arrivals(
        &traffic,
        &spatial,
        &internal,
        &Arrivals::default(),
        false,
        GeometryDirectionProfile::Balanced2Deg,
        None,
    )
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
        let part = super::super::s1::clip_paths(&traffic, HashSet::from([path.id.as_str()]));
        let error = run(&part).unwrap_err().to_string();
        assert!(error.contains("DirectionDiscontinuity"), "{error}");
    }
}

#[test]
fn executable_pair_preserves_both_arrivals_and_rejects_an_incomplete_controller() {
    use crate::convert::topology::convert_static_from_inputs;
    const NET: &str = include_str!("../../../../tests/fixtures/minimal/paired-turns.net.xml");
    const PROFILES: &str = include_str!("../../../../tests/fixtures/minimal/vtypes.add.xml");
    const SIGNAL: &str = r#"<additional><tlLogic id="J" type="static" programID="1" offset="0"><phase duration="31" state="Gr"/><phase duration="4" state="rG"/></tlLogic></additional>"#;
    const DUE: &str = r#"<routes>
        <vehicle id="turnA" type="passenger1" depart="28800" departPos="random" arrivalPos="random"><route edges="inA outA"/></vehicle>
        <vehicle id="turnB" type="passenger1" depart="28801" departPos="random" arrivalPos="random"><route edges="inB outB"/></vehicle>
    </routes>"#;
    let profiles = VehicleProfiles::explicit_xml(PROFILES).unwrap();
    let run = |net: &str, survey| {
        convert_static_from_inputs(
            net,
            SIGNAL,
            &profiles,
            [DUE, "<routes/>", "<routes/>"],
            &TopologyConvertOptions {
                emit_infeasibility_report: survey,
                ..Default::default()
            },
            geom::ReportSource::unverified_unknown(),
        )
    };
    assert_eq!(
        run(NET, true)
            .unwrap()
            .topology
            .infeasibility_report
            .unwrap()
            .total(),
        2
    );
    let result = run(NET, false).unwrap();
    assert!(
        result
            .topology
            .geometry_recovery
            .keys()
            .map(String::as_str)
            .eq(["sumo::J_0_0", "sumo::J_1_0"])
    );
    assert_eq!(result.topology.counts.maneuver_gates, 2);
    assert_eq!(result.topology.counts.lane_edges, 8);
    let revision =
        crate::convert::routes::compiled::checked_revision(&result.topology.network_lfca).unwrap();
    let manifest = crate::output::pipeline::build_manifest_toml(&result, false).unwrap();
    let routes =
        crate::read_route_catalog(&revision, &manifest, result.routes_toml.as_ref().unwrap())
            .unwrap();
    assert_eq!(routes.len(), 2);
    let kink = NET.replace("6734.43,7388.14", "6736.00,7388.14");
    let error = run(&kink, false)
        .expect_err("second turn cannot be recovered")
        .to_string();
    assert!(
        error.contains("no qualified") && error.contains("sumo::J_1_0"),
        "{error}"
    );
}

#[test]
fn compact_compiles_three_failed_turns_with_their_shared_signal_controller() {
    use crate::convert::topology::convert_static_from_inputs;
    use laneflow_static_contract::{EntityKind, ManeuverGateOrdinal};

    const NETWORK: &str = include_str!("../../../../tests/fixtures/minimal/three-turns.net.xml");
    const PROFILES: &str = include_str!("../../../../tests/fixtures/minimal/vtypes.add.xml");
    const SIGNAL: &str = r#"<additional><tlLogic id="J" type="static" programID="1" offset="0"><phase duration="31" state="Grr"/><phase duration="4" state="rGG"/></tlLogic></additional>"#;
    const DUE: &str = r#"<routes><vehicle id="third" type="passenger1" depart="28800" departPos="random" arrivalPos="random"><route edges="inC outC"/></vehicle></routes>"#;
    let profiles = VehicleProfiles::explicit_xml(PROFILES).unwrap();
    let run = |direction_profile| {
        convert_static_from_inputs(
            NETWORK,
            SIGNAL,
            &profiles,
            [DUE, "<routes/>", "<routes/>"],
            &TopologyConvertOptions {
                direction_profile,
                ..Default::default()
            },
            geom::ReportSource::unverified_unknown(),
        )
    };
    let strict = run(GeometryDirectionProfile::Balanced2Deg)
        .unwrap_err()
        .to_string();
    assert!(
        strict.contains("3 failed") && strict.contains("unsupported recovery component"),
        "{strict}"
    );

    let compact = run(GeometryDirectionProfile::Compact5Deg).unwrap();
    let recovered = &compact.topology.geometry_recovery;
    assert!(
        recovered
            .keys()
            .map(String::as_str)
            .eq(["sumo::J_0_0", "sumo::J_1_0", "sumo::J_2_0"])
    );
    let revision = crate::convert::routes::compiled::checked_revision_with_spatial(
        &compact.topology.network_lfca,
        laneflow_static_network::SpatialBuildOption::RetainAvailable,
    )
    .unwrap();
    assert_eq!(
        revision.spatial().unwrap().direction_profile(),
        GeometryDirectionProfile::Compact5Deg as u8
    );
    let traffic = revision.traffic();
    let counts = traffic.entity_counts();
    assert_eq!(counts.count(EntityKind::SignalController), 1);
    assert_eq!(counts.count(EntityKind::StopLine), 3);
    assert_eq!(counts.count(EntityKind::ManeuverGate), 3);
    for gate in 0..3 {
        assert!(
            traffic
                .relations()
                .maneuver_gate(ManeuverGateOrdinal::from_raw(gate))
                .unwrap()
                .signal_group()
                .is_some()
        );
    }
    let manifest = crate::output::pipeline::build_manifest_toml(&compact, false).unwrap();
    let routes =
        crate::read_route_catalog(&revision, &manifest, compact.routes_toml.as_ref().unwrap())
            .unwrap();
    let cut = *routes.values().next().unwrap().edges().last().unwrap();
    let tail = crate::convert::routes::compiled::edge_ordinal(&revision, "sumo:outC_0").unwrap();
    assert_eq!(traffic.successors(cut), Some(&[tail][..]));
}

fn check_arrival_corner_component(
    traffic: &TrafficPackage,
    geometry: EdgeGeometry<'_>,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
) {
    let compact = EdgeGeometry {
        direction: GeometryDirectionProfile::Compact5Deg,
        ..geometry
    };
    for (edge, failed, paths, chord_only) in [
        ("sumo:-32414#0_0", 6, 7, None),
        ("sumo:-32414#0_1", 11, 12, Some(true)),
    ] {
        let component = Component::discover(traffic, compact, edge).unwrap();
        let part = component.clip(traffic);
        assert_eq!(component.failed.len(), failed);
        assert_eq!(part.maneuver_paths.len(), paths);
        let (artifact, cuts) =
            arrival_recovery::compile(&part, traffic, compact, &[], internal, arrivals).unwrap();
        let evidence = serde_json::to_value(&artifact.geometry_recovery[edge]).unwrap();
        let adjustment = &evidence["externalSourceCorners"]["arrivalAdjustment"];
        assert!(adjustment["scale"].as_f64().unwrap() > 1.);
        assert_eq!(
            adjustment
                .get("chordOnly")
                .and_then(serde_json::Value::as_bool),
            chord_only
        );
        assert_eq!(
            cuts.lane(edge)
                .iter()
                .map(|c| c.position_mm)
                .collect::<Vec<_>>(),
            [41_941, 49_622]
        );
        let revision =
            crate::convert::routes::compiled::checked_revision(&artifact.network_lfca).unwrap();
        for cut in cuts.lane(edge) {
            assert!(cut.is_arrival);
            assert!(crate::convert::routes::compiled::edge_ordinal(&revision, &cut.key).is_some());
        }
        assert!(
            arrival_recovery::compile(&part, traffic, geometry, &[], internal, arrivals).is_err()
        );
    }
}

fn check_arrival_fillet_users(
    traffic: &TrafficPackage,
    geometry: EdgeGeometry<'_>,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
) {
    let compact = EdgeGeometry {
        direction: GeometryDirectionProfile::Compact5Deg,
        ..geometry
    };
    let original = "sumo:--32386#1_0";
    let fillet = "sumo:--30422_0";
    let users = arrival_users(
        traffic,
        original,
        compact,
        &ArrivalNeighbors::default(),
        |_| false,
    )
    .unwrap();
    assert_eq!(
        (users.maneuver_paths.len(), users.lane_graph.edges.len()),
        (21, 46)
    );
    let (artifact, cuts) =
        arrival_recovery::compile(&users, traffic, compact, &[], internal, arrivals).unwrap();
    assert!(matches!(
        artifact.geometry_recovery[original].measurement,
        crate::output::report::RecoveryMeasurement::Arrival { .. }
    ));
    let info = serde_json::to_value(&artifact.geometry_recovery[fillet]).unwrap();
    assert!(info["externalFillet"]["arrivalAdjustment"].is_object());
    let revision =
        crate::convert::routes::compiled::checked_revision(&artifact.network_lfca).unwrap();
    for (id, position) in [(original, 14_270), (fillet, 18_099)] {
        let cut = cuts
            .lane(id)
            .iter()
            .find(|c| c.is_arrival && c.position_mm == position)
            .unwrap();
        assert!(crate::convert::routes::compiled::edge_ordinal(&revision, &cut.key).is_some());
    }
}

fn check_source_angle_component(
    traffic: &TrafficPackage,
    geometry: EdgeGeometry<'_>,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
) {
    let id = "sumo:--31910#0_1";
    let component = Component::discover(traffic, geometry, id).unwrap();
    assert_eq!(component.failed, BTreeSet::from([id]));
    let part = component.clip(traffic);
    assert_eq!(
        (part.maneuver_paths.len(), part.lane_graph.edges.len()),
        (3, 7)
    );
    let (artifacts, cuts) =
        arrival_recovery::compile(&part, traffic, geometry, &[], internal, arrivals).unwrap();
    let report = serde_json::to_value(&artifacts.geometry_recovery[id]).unwrap();
    assert!(report["externalFillet"]["chordM"].as_f64().is_some());
    let expected = &arrivals.roads["--31910#0"].vehicles_at;
    assert_eq!(expected.len(), 12);
    assert!(cuts.lane(id).iter().all(|cut| cut.is_arrival));
    assert!(
        cuts.lane(id)
            .iter()
            .map(|cut| cut.position_mm)
            .eq(expected.keys().copied())
    );
    let revision =
        crate::convert::routes::compiled::checked_revision(&artifacts.network_lfca).unwrap();
    assert_eq!(artifacts.counts.lane_edges, 19);
    for cut in cuts.lane(id) {
        assert!(crate::convert::routes::compiled::edge_ordinal(&revision, &cut.key).is_some());
    }
}

fn check_mixed_signal_approach(traffic: &TrafficPackage, geometry: EdgeGeometry<'_>) {
    let component = Component::discover(traffic, geometry, "sumo::-13968_0_0").unwrap();
    let part = component.clip(traffic);
    assert_eq!(component.failed.len(), 9);
    assert_eq!(part.maneuver_paths.len(), 14);
    assert_eq!(part.lane_graph.edges.len(), 32);
    assert_eq!(part.signals.controllers.len(), 1);
    assert_eq!(part.signals.stop_lines.len(), 8);
    assert_eq!(part.signals.maneuver_gates.len(), 14);
    let entry: BTreeMap<_, _> = part
        .signals
        .maneuver_gates
        .iter()
        .filter(|g| g.stop_line_id == "sumo:stop:--31056#2_0")
        .map(|g| {
            assert_eq!(g.transition_index, 0);
            (g.maneuver_path_id.as_str(), g.signal_control.group_id())
        })
        .collect();
    assert_eq!(
        entry,
        BTreeMap::from([
            (
                "sumo:-13968:--31056#2_0-to---30646#0_0::-13968_7_0",
                Some("sumo:-13968:group-2"),
            ),
            ("sumo:-13968:--31056#2_0-to---31056#1_0::-13968_8_0", None),
        ])
    );
}

fn check_source_bearing_component(
    traffic: &TrafficPackage,
    geometry: EdgeGeometry<'_>,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
) {
    let external = ["sumo:-32764#4_1", "sumo:-32764#5_1"];
    let component = Component::discover(traffic, geometry, external[0]).unwrap();
    assert_eq!(
        component.failed,
        BTreeSet::from([external[0], external[1], "sumo::-17188_5_1"])
    );
    let part = component.clip(traffic);
    assert_eq!(part.maneuver_paths.len(), 8);
    assert_eq!(part.lane_graph.edges.len(), 17);
    let (artifacts, cuts) =
        arrival_recovery::compile(&part, traffic, geometry, &[], internal, arrivals).unwrap();
    for id in external {
        let report = serde_json::to_value(&artifacts.geometry_recovery[id]).unwrap();
        assert!(report["externalBearingMesh"].is_object());
    }
    let revision =
        crate::convert::routes::compiled::checked_revision(&artifacts.network_lfca).unwrap();
    let arrivals: Vec<_> = cuts
        .mapped_arrivals()
        .flat_map(|(_, rows)| rows.iter().filter(|row| row.is_arrival))
        .collect();
    assert_eq!(arrivals.len(), 1);
    assert!(crate::convert::routes::compiled::edge_ordinal(&revision, &arrivals[0].key).is_some());
    assert_eq!(artifacts.counts.lane_edges, 18);
}

fn check_independent_sibling_users(
    traffic: &TrafficPackage,
    geometry: EdgeGeometry<'_>,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
) {
    let id = "sumo:-31818#16_0";
    let sibling = "sumo:-31818#16_1";
    let part = arrival_lane(traffic, id);
    let run = |source: &TrafficPackage, direction| {
        arrival_recovery::compile(
            &part,
            source,
            EdgeGeometry {
                direction,
                ..geometry
            },
            &[],
            internal,
            arrivals,
        )
    };
    // 局部只有一条边，准入及完整使用方仍按全网原始成员判断。
    assert!(run(traffic, GeometryDirectionProfile::Balanced2Deg).is_err());
    let (artifact, cuts) = run(traffic, GeometryDirectionProfile::Compact5Deg).unwrap();
    assert!(artifact.geometry_recovery.contains_key(id));
    assert_eq!(
        cuts.lane(id)
            .iter()
            .map(|c| c.position_mm)
            .collect::<Vec<_>>(),
        [2_735, 33_531, 53_183]
    );
    let mut broken = traffic.clone();
    broken
        .maneuver_paths
        .iter_mut()
        .find(|p| p.exit_edge_id == sibling)
        .unwrap()
        .internal_edge_ids
        .clear();
    assert!(run(&broken, GeometryDirectionProfile::Compact5Deg).is_err());
}

fn check_source_arrival_components(
    traffic: &TrafficPackage,
    geometry: EdgeGeometry<'_>,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
) {
    for (road, station, path) in [
        (
            "--30528#10",
            56_550,
            "sumo:-9500:--30528#11_0-to---30528#10_0::-9500_1_0",
        ),
        (
            "--30856#14",
            149_869,
            "sumo:-22900:--30856#14_1-to---30856#13_1::-22900_1_1",
        ),
        (
            "--31066#3",
            77_889,
            "sumo:-12878:--31066#3_0-to---31066#2_0::-12878_1_0",
        ),
        (
            "--32386#1",
            14_270,
            "sumo:-15532:--32386#1_0-to---32386#0_0::-15532_3_0",
        ),
        (
            "-30384#4",
            101,
            "sumo:-27034:-30384#4_1-to--30384#5_1::-27034_0_1",
        ),
        (
            "-31648#3",
            79_823,
            "sumo:-1046:-31648#3_0-to--31648#4_0::-1046_3_0",
        ),
        (
            "-31818#16",
            2_735,
            "sumo:-19566:-31818#16_0-to--31818#17_0::-19566_0_0",
        ),
        (
            "-32340#2",
            128_387,
            "sumo:-19538:-32340#2_0-to--32340#3_0::-19538_6_0",
        ),
        (
            "--32938",
            13_895,
            "sumo:-13668:-32740#1_0-to---32938_0::-13668_1_0.:-13668_6_0",
        ),
    ] {
        assert!(arrivals.roads[road].vehicles_at.contains_key(&station));
        let mut component = Component {
            paths: BTreeSet::from([path]),
            ..Default::default()
        }
        .expand(traffic, |id| geometry.repair(id).is_err())
        .unwrap();
        component.include_road_lanes(traffic);
        let part = component.clip(traffic);
        let result = arrival_recovery::compile(&part, traffic, geometry, &[], internal, arrivals);
        if road != "--32938" {
            assert!(
                result.is_err(),
                "unexpected recovery on {road} at {station}"
            );
            continue;
        }
        let (artifacts, cuts) = result.unwrap();
        let id = "sumo:--32938_0";
        assert_eq!(
            cuts.lane(id)
                .iter()
                .map(|c| c.position_mm)
                .collect::<Vec<_>>(),
            [7_403, 10_649, 13_895, 18_966, 24_848]
        );
        assert!(matches!(
            artifacts.geometry_recovery[id].measurement,
            crate::output::report::RecoveryMeasurement::Arrival { .. }
        ));
        let users = arrival_users(traffic, id, geometry, &ArrivalNeighbors::default(), |_| {
            false
        })
        .unwrap();
        assert_eq!(
            (users.maneuver_paths.len(), users.lane_graph.edges.len()),
            (2, 6)
        );
        let (both, _) =
            arrival_recovery::compile(&users, traffic, geometry, &[], internal, arrivals).unwrap();
        assert_eq!(both.geometry_recovery[id], artifacts.geometry_recovery[id]);
        assert!(both.geometry_recovery.contains_key("sumo::-13668_4_0"));
        // 同一旧分量可单独编译，但完整来源中的另一条机动失效后必须拒绝。
        let mut broken = traffic.clone();
        let other = broken
            .maneuver_paths
            .iter_mut()
            .find(|p| p.exit_edge_id == id && p.id != path)
            .unwrap();
        other.internal_edge_ids.clear();
        let only = arrival_recovery::compile(&part, &broken, geometry, &[], internal, arrivals);
        assert!(only.is_err(), "failed user outside the old component");
    }
}

#[test]
fn executable_xml_recovers_turn_and_preserves_the_arrival_cut() {
    use crate::convert::topology::convert_static_from_inputs;
    const WHOLE: &str = include_str!("../../../../tests/fixtures/minimal/recoverable-turn.net.xml");
    const RETAINED: &str = include_str!("../../../../tests/fixtures/minimal/retained-bend.net.xml");
    const LOCAL: &str =
        include_str!("../../../../tests/fixtures/minimal/local-sampling-turn.net.xml");
    const REFIT: &str = include_str!("../../../../tests/fixtures/minimal/local-refit-turn.net.xml");
    const PROFILES: &str = include_str!("../../../../tests/fixtures/minimal/vtypes.add.xml");
    const SIGNAL: &str = r#"<additional><tlLogic id="J" type="static" programID="1" offset="0"><phase duration="31" state="G"/><phase duration="4" state="r"/></tlLogic></additional>"#;
    const DUE: &str = r#"<routes><vehicle id="turn" type="passenger1" depart="28800" departPos="random" arrivalPos="random"><route edges="in out"/></vehicle></routes>"#;
    let profiles = VehicleProfiles::explicit_xml(PROFILES).unwrap();
    use GeometryDirectionProfile::{Balanced2Deg, Compact5Deg};
    let run = |net, survey, direction_profile| {
        convert_static_from_inputs(
            net,
            SIGNAL,
            &profiles,
            [DUE, "<routes/>", "<routes/>"],
            &TopologyConvertOptions {
                emit_infeasibility_report: survey,
                direction_profile,
                ..Default::default()
            },
            geom::ReportSource::unverified_unknown(),
        )
    };
    for (net, kept, local, refit, direction) in [
        (WHOLE, false, false, false, Balanced2Deg),
        (WHOLE, false, false, false, Compact5Deg),
        (RETAINED, true, false, false, Balanced2Deg),
        (LOCAL, true, true, false, Balanced2Deg),
        (REFIT, true, false, true, Balanced2Deg),
    ] {
        let original = run(net, true, direction).unwrap();
        assert_eq!(original.topology.infeasibility_report.unwrap().total(), 1);
        assert!(original.topology.network_lfca.is_empty());
        let result = run(net, false, direction).unwrap();
        assert_eq!(
            result.topology.geometry_recovery.keys().collect::<Vec<_>>(),
            ["sumo::J_0_0"]
        );
        let report =
            serde_json::to_value(&result.topology.geometry_recovery["sumo::J_0_0"]).unwrap();
        assert_eq!(report.get("retainedReferenceKnot").is_some(), kept);
        assert_eq!(report.get("localSampling").is_some(), local);
        assert_eq!(report.get("localRefit").is_some(), refit);
        if refit {
            let turn = report["localRefit"]["turnRadians"]
                .as_f64()
                .unwrap()
                .to_degrees();
            assert!(turn > 0.0 && turn <= 1.95);
        }
        assert_eq!(result.topology.counts.maneuver_gates, 1);
        assert_eq!(result.topology.counts.lane_edges, 4);
        assert_eq!(result.population_record_count, 1);
        assert!(!result.topology.network_lfca.is_empty());
        let revision = crate::convert::routes::compiled::checked_revision_with_spatial(
            &result.topology.network_lfca,
            laneflow_static_network::SpatialBuildOption::RetainAvailable,
        )
        .unwrap();
        assert_eq!(
            revision.spatial().unwrap().direction_profile(),
            direction as u8
        );
        let published = revision.traffic();
        let counts = published.entity_counts();
        use laneflow_static_contract::{EntityKind, ManeuverGateOrdinal};
        assert_eq!(counts.count(EntityKind::StopLine), 1);
        assert_eq!(counts.count(EntityKind::ManeuverGate), 1);
        assert_eq!(counts.count(EntityKind::SignalController), 1);
        assert!(
            published
                .relations()
                .maneuver_gate(ManeuverGateOrdinal::from_raw(0))
                .unwrap()
                .signal_group()
                .is_some()
        );
        let manifest = crate::output::pipeline::build_manifest_toml(&result, false).unwrap();
        let routes =
            crate::read_route_catalog(&revision, &manifest, result.routes_toml.as_ref().unwrap())
                .unwrap();
        assert_eq!(routes.len(), 1);
        let cut = *routes.values().next().unwrap().edges().last().unwrap();
        let tail = crate::convert::routes::compiled::edge_ordinal(&revision, "sumo:out_0").unwrap();
        assert_eq!(published.successors(cut), Some(&[tail][..]));
    }
}
