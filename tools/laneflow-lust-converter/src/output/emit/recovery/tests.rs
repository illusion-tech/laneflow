use super::*;
use crate::config::Delivery;
use crate::convert::profiles::VehicleProfiles;
use crate::convert::topology::{
    TopologyConvertOptions, convert_network_topology_with_tll_and_profiles,
};
use crate::output::model::{Centerline, SpatialEdge};
use crate::source::verify::prepare_verified_lust_inputs;
use crate::sumo::{parse_sumo_network_xml, parse_tll_static_xml};

/// 车道 `lane` 发不出几何，原因是它所在的一组车道里有一条没有合格的恢复候选。
fn assert_no_candidate(error: &Error, lane: &str) {
    assert_not_recovered(error, lane, ModelFault::RecoveryCandidateMissing);
}

/// 车道不能发射，原因是形状恢复以 `cause` 告终。
fn assert_not_recovered(error: &Error, lane: &str, cause: ModelFault) {
    assert_eq!(
        error.rejection(),
        (
            crate::RejectionCode::LaneNotEmittable,
            vec![lane.to_owned()]
        ),
        "{error}"
    );
    assert_eq!(
        error.model_fault().map(|(fault, _)| fault),
        Some(cause),
        "{error}"
    );
}

mod paired;
mod shape;
mod strict;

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
    assert_eq!(survey.unwrap().infeasibility_report.unwrap().total(), 7_510);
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
    let clamps = geom::boundary_clamps(&traffic.maneuver_paths, &curves).unwrap();
    let keys = path_keys(&traffic).unwrap();
    let internal: HashSet<String> = traffic
        .lane_graph
        .edges
        .iter()
        .filter(|e| e.road.is_none())
        .map(|e| e.id.clone())
        .collect();
    let geometry = EdgeGeometry {
        mapping_neighbors: None,
        full_traffic: &traffic,
        requests: None,
        enable_shape: false,
        arrival_programs: None,
        curves: &curves,
        regeneration: None,
        approaches: &approaches,
        internal_lanes: &internal,
        clamps: &clamps,
        keys: &keys,
        pinned_layout: false,
        direction: GeometryDirectionProfile::Balanced2Deg,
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
            if counts[0] == 4 { 3_631 } else { 16_183 }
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
        let arrivals = along_whole_lanes(arrivals);
        check_source_arrival_components(&traffic, fixed_geometry, &internal, &arrivals);
        check_corridor_cap_arrival(&traffic, fixed_geometry, &internal, &arrivals);
        check_independent_sibling_users(&traffic, fixed_geometry, &internal, &arrivals);
        check_cornered_lane_arrivals(&traffic, fixed_geometry, &internal, &arrivals);
        check_source_bearing_component(&traffic, fixed_geometry, &internal, &arrivals);
        check_arrival_at_a_sharp_corner(&traffic, fixed_geometry, &internal, &arrivals);
        check_arrival_users(&traffic, fixed_geometry, &internal, &arrivals);
    }
    // 这一对路口内车道没有合格的恢复候选。
    {
        let pair = ["sumo::-13682_7_0", "sumo::-13682_8_0"];
        let component = Component::discover(&traffic, fixed_geometry, pair[1]).unwrap();
        assert_eq!(component.failed, BTreeSet::from(pair));
        let part = component.clip(&traffic);
        assert_eq!(
            (part.maneuver_paths.len(), part.lane_graph.edges.len()),
            (1, 4)
        );
        let error = compile_graph(
            &part,
            fixed_geometry,
            None,
            &[],
            &RecoveryMode::Network,
            &internal,
            &Arrivals::default(),
        )
        .err()
        .unwrap();
        assert_no_candidate(&error, pair[0]);
        // 说明文字列出整组的规模和没有通过的车道。
        let text = error.to_string();
        assert!(
            text.contains("1 paths, 4 edges, 2 failed") && text.contains(pair[1]),
            "{error}"
        );
    }
    for (pair, paths, controllers) in [
        (["sumo::-16136_4_0", "sumo::-16136_4_1"], 9, 1),
        (["sumo::-10666_5_0", "sumo::-10666_8_0"], 1, 0),
        (["sumo::-6418_11_0", "sumo::-6418_3_0"], 1, 0),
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
        crate::convert::routes::compiled::checked_revision(&artifacts.network_lfca).unwrap();
    }
    // 每行：车道、编制长度、局部重拟合的段数、是否保留参考折点。
    for (seed, length_mm, refit_segments, retained) in [
        ("sumo::-10046_0_0", 5_584, None, false),
        ("sumo::-10246_2_0", 5_477, Some(30), true),
        ("sumo::-22374_4_0", 5_194, Some(13), true),
        ("sumo::-29582_4_0", 5_389, Some(26), true),
        ("sumo::-11478_7_0", 5_482, Some(33), true),
        ("sumo::-1008_5_0", 5_412, None, true),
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
        let artifacts = compiled.unwrap();
        let evidence = &artifacts.geometry_recovery[seed];
        assert_eq!(evidence.compiled_length_mm, length_mm);
        let report = serde_json::to_value(evidence).unwrap();
        assert_eq!(report["retainedReferenceKnot"].as_u64().is_some(), retained);
        assert_eq!(report["sourceTurn"].is_object(), !retained);
        assert_eq!(report["localRefit"]["segments"].as_u64(), refit_segments);
        for direction in ["curve_to_source_estimate_m", "source_to_curve_estimate_m"] {
            assert!(
                report["candidateFitM"][direction].as_f64().unwrap()
                    <= report["referenceFitM"][direction].as_f64().unwrap()
            );
        }
        crate::convert::routes::compiled::checked_revision(&artifacts.network_lfca).unwrap();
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
    .unwrap();
    assert_not_recovered(&err, "sumo::-1000_5_0", ModelFault::BudgetSharedTurn);
    // 说明文字给出停在哪一项额度上。
    let err = err.to_string();
    assert!(
        err.contains("sumo::-1000_5_0") && err.contains("budget_stopped: shared-turn window"),
        "{err}"
    );
    // 路口内车道的端向取所接外部车道的端弦方向，这三处接缝不再超出方向限制，也不需要恢复。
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
        let part = clip_fixed_paths(&traffic, HashSet::from([path.id.as_str()]));
        assert!(run(&part).unwrap().geometry_recovery.is_empty());
    }
}

/// 从任一机动开始裁剪都带上同一停止线的全部出发机动，即使它的门不受信号控制；
/// 只以该车道为终点的机动不会带入停止线。门缺失时停止线仍保留，由编译器拒绝缺失覆盖。
#[test]
fn a_stop_line_keeps_all_departures_but_not_arrivals() {
    let mut traffic = successor_tests::small_observation().traffic.unwrap();
    let [path, other] = [0, 1].map(|i| traffic.maneuver_paths[i].clone());
    assert_eq!(path.entry_edge_id, other.entry_edge_id);
    let gate = traffic
        .signals
        .maneuver_gates
        .iter_mut()
        .find(|gate| gate.maneuver_path_id == path.id)
        .unwrap();
    gate.signal_control = crate::output::model::SignalControl::None;
    let mut arriving = path.clone();
    arriving.id = "arriving".into();
    arriving.entry_edge_id = path.exit_edge_id.clone();
    arriving.internal_edge_ids.clear();
    arriving.exit_edge_id = path.entry_edge_id.clone();
    traffic.maneuver_paths.push(arriving.clone());

    let clip = |traffic: &TrafficPackage, id: &str| {
        let part = clip_fixed_paths(traffic, HashSet::from([id]));
        let paths: BTreeSet<_> = part.maneuver_paths.into_iter().map(|p| p.id).collect();
        let signals = part.signals;
        (
            paths,
            [
                signals.stop_lines.len(),
                signals.maneuver_gates.len(),
                signals.controllers.len(),
            ],
        )
    };
    let departures = BTreeSet::from([path.id.clone(), other.id.clone()]);
    for seed in [&path, &other] {
        assert_eq!(clip(&traffic, &seed.id), (departures.clone(), [1, 2, 1]));
    }
    assert_eq!(
        clip(&traffic, &arriving.id),
        (BTreeSet::from([arriving.id.clone()]), [0, 0, 0])
    );

    traffic
        .signals
        .maneuver_gates
        .retain(|gate| gate.maneuver_path_id != path.id);
    assert_eq!(clip(&traffic, &path.id), (departures.clone(), [1, 1, 1]));
    traffic.signals.maneuver_gates.clear();
    assert_eq!(clip(&traffic, &path.id).1[..2], [1, 0]);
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
    let routes = crate::read_route_catalog(
        &revision,
        &result.topology.profiles_lfps,
        &manifest,
        result.routes_toml.as_ref().unwrap(),
    )
    .unwrap();
    assert_eq!(routes.len(), 2);
    let kink = NET.replace("6734.43,7388.14", "6736.00,7388.14");
    let error = run(&kink, false).expect_err("second turn cannot be recovered");
    assert_no_candidate(&error, "sumo::J_0_0");
    // 没有候选的是同组的第二个转弯，说明文字须指明它。
    assert!(
        error
            .to_string()
            .contains("no qualified candidate for \"sumo::J_1_0\""),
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
    let strict = run(GeometryDirectionProfile::Balanced2Deg).unwrap_err();
    assert_eq!(
        strict.model_fault().map(|(fault, _)| fault),
        Some(ModelFault::RecoveryComponentUnsupported),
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
    let routes = crate::read_route_catalog(
        &revision,
        &compact.topology.profiles_lfps,
        &manifest,
        compact.routes_toml.as_ref().unwrap(),
    )
    .unwrap();
    let cut = *routes.values().next().unwrap().edges().last().unwrap();
    let tail = crate::convert::routes::compiled::edge_ordinal(&revision, "sumo:outC_0").unwrap();
    assert_eq!(traffic.successors(cut), Some(&[tail][..]));
}

/// `-32414#0` 的两条车道各有七个约 22.6° 的折点，49,622 mm 的到达站位离其中一个不到 0.1 m。
/// 两条车道都能按基础规则发射，但倒圆在折点处偏离来源约 0.1 m，超出到达点的 50 mm 上限，
/// 原程序上建立不了到达站位的对应。5° 方向档下各自改用折点处更贴近来源的严格候选，
/// 两个到达位置都发布并能从制品读回；2° 方向档下没有合格候选，车道照常发布但不提供到达位置。
fn check_arrival_at_a_sharp_corner(
    traffic: &TrafficPackage,
    geometry: EdgeGeometry<'_>,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
) {
    let compact = EdgeGeometry {
        direction: GeometryDirectionProfile::Compact5Deg,
        ..geometry
    };
    assert!(arrivals.roads["-32414#0"].vehicles_at.contains_key(&49_622));
    for edge in ["sumo:-32414#0_0", "sumo:-32414#0_1"] {
        assert!(compact.repair(edge).is_ok());
        let part = Component::discover(traffic, compact, edge)
            .unwrap()
            .clip(traffic);
        let lane = part.lane_graph.edges.iter().find(|e| e.id == edge).unwrap();
        assert!(
            compact
                .arrival_stations(lane, arrivals, &compact.repair(edge).unwrap().program)
                .is_none()
        );
        let (artifact, cuts) = arrival_recovery::compile(
            &part,
            compact,
            &[],
            internal,
            arrivals,
            &mut Default::default(),
        )
        .unwrap();
        let evidence = serde_json::to_value(&artifact.geometry_recovery[edge]).unwrap();
        let adjustment = &evidence["externalSourceCorners"]["arrivalAdjustment"];
        assert!(adjustment["scale"].as_f64().unwrap() > 1., "{evidence}");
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
        let balanced = arrival_recovery::compile(
            &part,
            geometry,
            &[],
            internal,
            arrivals,
            &mut Default::default(),
        );
        if edge == "sumo:-32414#0_0" {
            // 2° 方向档下这个分量有路口内车道发射不出，与到达位置无关。
            assert!(balanced.is_err());
        } else {
            // 2° 方向档下折点处没有偏离在 50 mm 以内的候选：车道照常发布，不提供到达位置。
            let (artifact, cuts) = balanced.unwrap();
            assert!(!artifact.geometry_recovery.contains_key(edge));
            assert!(cuts.lane(edge).is_empty());
        }
    }
}

fn check_arrival_users(
    traffic: &TrafficPackage,
    geometry: EdgeGeometry<'_>,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
) {
    let compact = EdgeGeometry {
        direction: GeometryDirectionProfile::Compact5Deg,
        ..geometry
    };
    // 两条外部车道都按基础规则发射，紧邻折点的到达站位在发射时设为折点。
    // 完整使用方里只有两条路口内车道需要恢复。
    let lane = "sumo:--32386#1_0";
    let neighbor = "sumo:--30422_0";
    let users = arrival_users(traffic, lane, compact, |_| false).unwrap();
    assert_eq!(
        (users.maneuver_paths.len(), users.lane_graph.edges.len()),
        (5, 12)
    );
    let (artifact, cuts) = arrival_recovery::compile(
        &users,
        compact,
        &[],
        internal,
        arrivals,
        &mut Default::default(),
    )
    .unwrap();
    assert!(
        artifact
            .geometry_recovery
            .keys()
            .map(String::as_str)
            .eq(["sumo::-15532_2_0", "sumo::-16024_0_0"])
    );
    let revision =
        crate::convert::routes::compiled::checked_revision(&artifact.network_lfca).unwrap();
    for (id, position) in [(lane, 14_270), (neighbor, 18_099)] {
        let cut = cuts
            .lane(id)
            .iter()
            .find(|c| c.is_arrival && c.position_mm == position)
            .unwrap();
        assert!(crate::convert::routes::compiled::edge_ordinal(&revision, &cut.key).is_some());
    }
}

/// 这条车道的 23 个来源折点里最大的 16.4°，按基础规则直接发射。到达站位都不在倒圆
/// 偏离超过 50 mm 的范围内，12 个站位全部发布。
fn check_cornered_lane_arrivals(
    traffic: &TrafficPackage,
    geometry: EdgeGeometry<'_>,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
) {
    let id = "sumo:--31910#0_1";
    assert!(geometry.repair(id).is_ok());
    let part = Component::discover(traffic, geometry, id)
        .unwrap()
        .clip(traffic);
    assert_eq!(
        (part.maneuver_paths.len(), part.lane_graph.edges.len()),
        (3, 7)
    );
    let (artifacts, cuts) = arrival_recovery::compile(
        &part,
        geometry,
        &[],
        internal,
        arrivals,
        &mut Default::default(),
    )
    .unwrap();
    assert!(artifacts.geometry_recovery.is_empty());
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
    assert_eq!(artifacts.counts.lane_edges, 25);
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
    // #4_1 按基础规则直接发射；#5_1 不能，由来源方位网格恢复。分量内的到达站位全部发布。
    let external = ["sumo:-32764#4_1", "sumo:-32764#5_1"];
    assert!(geometry.repair(external[0]).is_ok());
    let component = Component::discover(traffic, geometry, external[0]).unwrap();
    assert_eq!(component.failed, BTreeSet::from(external));
    let part = component.clip(traffic);
    assert_eq!(part.maneuver_paths.len(), 8);
    assert_eq!(part.lane_graph.edges.len(), 17);
    let (artifacts, cuts) = arrival_recovery::compile(
        &part,
        geometry,
        &[],
        internal,
        arrivals,
        &mut Default::default(),
    )
    .unwrap();
    assert!(
        artifacts
            .geometry_recovery
            .keys()
            .map(String::as_str)
            .eq([external[1]])
    );
    let report = serde_json::to_value(&artifacts.geometry_recovery[external[1]]).unwrap();
    assert!(report["externalBearingMesh"].is_object());
    let revision =
        crate::convert::routes::compiled::checked_revision(&artifacts.network_lfca).unwrap();
    let arrivals: Vec<_> = cuts
        .mapped_arrivals()
        .flat_map(|(_, rows)| rows.iter().filter(|row| row.is_arrival))
        .collect();
    assert_eq!(arrivals.len(), 163);
    for row in arrivals {
        assert!(crate::convert::routes::compiled::edge_ordinal(&revision, &row.key).is_some());
    }
    assert_eq!(artifacts.counts.lane_edges, 180);
}

fn check_independent_sibling_users(
    traffic: &TrafficPackage,
    geometry: EdgeGeometry<'_>,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
) {
    // 多车道路段上的一条独立车道，三个到达站位里有紧邻折点的。两档都在发射时把站位设为折点，
    // 不区分同路其他车道，也不产生恢复记录。
    let id = "sumo:-31818#16_0";
    let part = Component::seed(id).clip(traffic);
    for direction in [
        GeometryDirectionProfile::Balanced2Deg,
        GeometryDirectionProfile::Compact5Deg,
    ] {
        let (artifact, cuts) = arrival_recovery::compile(
            &part,
            EdgeGeometry {
                direction,
                ..geometry
            },
            &[],
            internal,
            arrivals,
            &mut Default::default(),
        )
        .unwrap();
        assert!(artifact.geometry_recovery.is_empty());
        assert_eq!(
            cuts.lane(id)
                .iter()
                .map(|c| c.position_mm)
                .collect::<Vec<_>>(),
            [2_735, 33_531, 53_183]
        );
    }
}

/// 历史走廊起点一侧的独立接头内只有一个到达站位，按原接头切开会留下约 16 mm 的过短余段。
/// 接头沿端弦缩短至该站位后可以发布。
fn check_corridor_cap_arrival(
    traffic: &TrafficPackage,
    geometry: EdgeGeometry<'_>,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
) {
    use crate::convert::routes::compiled::{checked_revision_with_spatial, edge_ordinal};
    let station_mm = 101;
    assert!(
        arrivals.roads["-30384#4"]
            .vehicles_at
            .keys()
            .eq(&[station_mm])
    );
    let mut component = Component {
        paths: BTreeSet::from(["sumo:-27034:-30384#4_1-to--30384#5_1::-27034_0_1"]),
        ..Default::default()
    }
    .expand(traffic, |id| geometry.repair(id).is_err())
    .unwrap();
    component.include_road_lanes(traffic);
    let part = component.clip(traffic);
    let (artifacts, cuts) = arrival_recovery::compile(
        &part,
        geometry,
        &[],
        internal,
        arrivals,
        &mut Default::default(),
    )
    .unwrap();
    assert!(artifacts.geometry_recovery.is_empty());
    let revision = checked_revision_with_spatial(
        &artifacts.network_lfca,
        laneflow_static_network::SpatialBuildOption::RetainAvailable,
    )
    .unwrap();
    let poses = revision.spatial().and_then(|s| s.lane_pose()).unwrap();
    for id in ["sumo:-30384#4_0", "sumo:-30384#4_1"] {
        // 两条车道都保留历史布局的两端接头和中央段。
        let rows = cuts.lane(id);
        assert_eq!(
            rows.iter()
                .map(|c| (c.position_mm, c.is_arrival))
                .collect::<Vec<_>>(),
            [(station_mm, true), (5_001, false), (10_003, false)]
        );
        let lane = part.lane_graph.edges.iter().find(|e| e.id == id).unwrap();
        let fraction =
            arrival::source_fraction(station_mm, geometry.source_interval(lane)).unwrap();
        let expected = arrival::StationMap::source_at(geometry.curves[id], fraction).unwrap();
        let fragment = |key: &str| {
            let ordinal = edge_ordinal(&revision, key).unwrap();
            let points = poses.lane_geometry(ordinal).unwrap().points().to_vec();
            (
                revision.traffic().lane_lengths_millimetres()[ordinal.index()],
                points,
            )
        };
        // 到达片段是一条长度等于来源站位的弦，终点偏差在接头的 5 mm 界内。
        let (length_mm, points) = fragment(&rows[0].key);
        assert_eq!((length_mm, points.len()), (station_mm, 2));
        let end = points[1];
        let error = libm::hypot(
            libm::hypot(
                expected[0] - f64::from(end.x),
                expected[1] - f64::from(end.y),
            ),
            expected[2] - f64::from(end.z),
        );
        assert!(
            error <= f64::from(laneflow_static_contract::SPATIAL_JOIN_POSITION_TOLERANCE_METERS),
            "{id}: arrival is {error} m from the source position"
        );
        // 切开后接头余下的首弦长于规范弦下限。
        let (_, rest) = fragment(&rows[1].key);
        let chord = libm::hypot(
            f64::from(rest[1].x - rest[0].x),
            f64::from(rest[1].z - rest[0].z),
        );
        assert!(
            chord > f64::from(laneflow_static_contract::SPATIAL_MIN_SEGMENT_LENGTH_METERS),
            "{id}: first chord after the arrival is {chord} m"
        );
    }
}

/// 把固定人口的到达站位改为沿整条车道取样。各用例核对发射规则怎样处理车道各处的站位，包括
/// 离道路起点很近的，所以不受人口取样规则的最小距离限制。
fn along_whole_lanes(arrivals: Arrivals) -> Arrivals {
    let mut roads = arrivals.roads;
    for road in roads.values_mut() {
        let length = u128::from(road.length_mm);
        let cells = length / 202;
        for id in std::mem::take(&mut road.vehicles_at)
            .into_values()
            .flatten()
        {
            let draw = u128::from(crate::convert::arrival::arrival_key(&id) >> 11);
            let middle = (2 * ((draw * cells) >> 53) + 1) * length / (2 * cells);
            let station = u32::try_from(middle).unwrap();
            road.vehicles_at.entry(station).or_default().push(id);
        }
    }
    Arrivals {
        roads,
        positions: Vec::new(),
    }
}

fn check_source_arrival_components(
    traffic: &TrafficPackage,
    geometry: EdgeGeometry<'_>,
    internal: &HashSet<String>,
    arrivals: &Arrivals,
) {
    // 这些到达站位都紧邻所在车道的发射折点。发射时把站位设为折点，所在分量直接编译，
    // 到达车道没有恢复记录。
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
        let (artifacts, cuts) = arrival_recovery::compile(
            &part,
            geometry,
            &[],
            internal,
            arrivals,
            &mut Default::default(),
        )
        .unwrap_or_else(|error| panic!("{road} at {station}: {error}"));
        let lane = format!("sumo:{road}_0");
        assert!(
            cuts.lane(&lane)
                .iter()
                .any(|c| c.is_arrival && c.position_mm == station),
            "{road} at {station}"
        );
        assert!(!artifacts.geometry_recovery.contains_key(&lane), "{road}");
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
        let routes = crate::read_route_catalog(
            &revision,
            &result.topology.profiles_lfps,
            &manifest,
            result.routes_toml.as_ref().unwrap(),
        )
        .unwrap();
        assert_eq!(routes.len(), 1);
        let cut = *routes.values().next().unwrap().edges().last().unwrap();
        let tail = crate::convert::routes::compiled::edge_ordinal(&revision, "sumo:out_0").unwrap();
        assert_eq!(published.successors(cut), Some(&[tail][..]));
    }
}
