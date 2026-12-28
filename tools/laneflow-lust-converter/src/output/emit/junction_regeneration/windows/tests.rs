use super::super::{
    FullJunctionRegeneration, FullJunctionSource, JunctionReplacement, JunctionStation,
    ReadbackFindings, RequestBindings, compile_full_network,
};
use super::*;
use crate::{
    config::Delivery,
    convert::{
        arrival::{Arrivals, DestinationRoad},
        junction::{
            NormalizedTopology, StubWeldGate, network_regeneration::NetworkRegenerationSource,
            normalize_junctions,
        },
        profiles::VehicleProfiles,
    },
    output::model::{Centerline, ManeuverPath, SpatialEdge, Units},
    source::verify::prepare_verified_lust_inputs,
    sumo::{SumoNetwork, parse_sumo_network_xml},
};

#[test]
fn merging_window_fragments_preserves_open_ends_and_gaps() {
    let axes = SourceAxes {
        members: [[0.0, 40.0]; 2],
        length_mm: 40_000,
    };
    let make = |lo, hi, open_end| Interval { lo, hi, open_end };
    let earlier = Coverage {
        axes,
        intervals: vec![make(2, 39_998, false)],
    };
    let mut after = Coverage {
        axes,
        intervals: vec![make(25_000, 39_998, false), make(2, 25_000, true)],
    };
    after.merge();
    assert!(after.covers(&earlier));
    after.intervals[0].open_end = true;
    assert!(!after.covers(&earlier));
    after.intervals = vec![make(2, 24_999, false), make(25_000, 39_998, false)];
    after.merge();
    assert!(!after.covers(&earlier));
}

#[test]
fn rejects_new_windows_and_preserves_paired_source_axes() {
    let axes = SourceAxes {
        members: [[5.0, 35.0], [5.0 / 40.0 * 40.002, 35.0 / 40.0 * 40.002]],
        length_mm: 30_000,
    };
    let full = SourceAxes {
        members: [[0.0, 40.0], [0.0, 40.002]],
        length_mm: 40_000,
    };
    assert!(full.pairs(axes.stations(2)));
    assert!(full.pairs(axes.stations(29_998)));
    assert!(!full.pairs([5.0, 5.001]));

    let key = ["sumo:C_0", "sumo:C_1", "passenger1"];
    let created = BTreeMap::from([(
        key,
        Coverage {
            axes: full,
            intervals: vec![Interval {
                lo: 2,
                hi: 39_998,
                open_end: false,
            }],
        },
    )]);
    let absent = BTreeMap::new();
    assert!(require_coverage(&absent, &created, LOST).is_ok());
    assert!(require_coverage(&created, &absent, ADDED).is_err());
}

/// 六款车型取自树内 fixture，与固定来源派生的车型逐项相同（见 `profiles::publication`）。
#[test]
fn full_network_preserves_source_lane_change_windows() {
    let profiles = VehicleProfiles::engineered_fixture().unwrap();
    check_full_network(profiles.rows(), false);
    check_full_network(profiles.rows(), true);
}

fn check_full_network(profiles: &[VehicleProfile], staggered: bool) {
    let xml = r#"<net version="0.27"><location netOffset="-285448.66,-5492398.13" convBoundary="0.00,0.00,13613.76,11455.04"/>
            <edge id="A" from="X" to="J"><lane id="A_0" index="0" speed="13.89" length="30" shape="6766.88,5727.52 6796.88,5727.52"/><lane id="A_1" index="1" speed="13.89" length="30" shape="6766.88,5730.82 6796.88,5730.82"/></edge>
            <edge id="C" from="J" to="Y"><lane id="C_0" index="0" speed="13.89" length="40" shape="6816.88,5727.52 6856.88,5727.52"/><lane id="C_1" index="1" speed="13.89" length="40" shape="6816.88,5730.82 6856.88,5730.82"/></edge>
            <edge id="D" from="P" to="Q"><lane id="D_0" index="0" speed="13.89" length="10" shape="6801.88,5724.22 6811.88,5724.22"/></edge>
            <edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" speed="13.89" length="20" shape="6796.88,5727.52 6816.88,5727.52"/></edge>
            <edge id=":J_1" function="internal"><lane id=":J_1_0" index="0" speed="13.89" length="20" shape="6796.88,5730.82 6816.88,5730.82"/></edge>
            <junction id="X" type="dead_end" incLanes="" intLanes=""/><junction id="Y" type="dead_end" incLanes="C_0 C_1" intLanes=""/>
            <junction id="P" type="dead_end" incLanes="" intLanes=""/><junction id="Q" type="dead_end" incLanes="D_0" intLanes=""/>
            <junction id="J" type="priority" incLanes="A_0 A_1" intLanes=":J_0_0 :J_1_0" shape="6792,5721 6822,5721 6822,5737 6792,5737">
               <request index="0" response="00" foes="00" cont="0"/><request index="1" response="00" foes="00" cont="0"/>
            </junction>
            <connection from="A" to="C" fromLane="0" toLane="0" via=":J_0_0"/><connection from=":J_0" to="C" fromLane="0" toLane="0"/>
            <connection from="A" to="C" fromLane="1" toLane="1" via=":J_1_0"/><connection from=":J_1" to="C" fromLane="0" toLane="1"/>
        </net>"#;
    let staggered_xml;
    let xml = if staggered {
        staggered_xml = xml
            .replace(
                r#"length="40" shape="6816.88,5730.82"#,
                r#"length="38" shape="6818.88,5730.82"#,
            )
            .replace(
                r#"length="20" shape="6796.88,5730.82 6816.88,5730.82"#,
                r#"length="22" shape="6796.88,5730.82 6818.88,5730.82"#,
            );
        staggered_xml.as_str()
    } else {
        xml
    };
    let network = parse_sumo_network_xml(xml).unwrap();
    let topology = normalize_junctions(&network, &StubWeldGate::Unrestricted).unwrap();
    let requests = RequestBindings::new(&network, &topology);
    let (traffic, spatial, internal) = source_models(&network, &topology, profiles);
    let arrivals = Arrivals {
        roads: BTreeMap::from([(
            "C".into(),
            DestinationRoad {
                reference_lane: "C_0".into(),
                length_mm: 40_000,
                vehicles_at: BTreeMap::from([
                    (10_000, vec!["at10".into()]),
                    (28_000, vec!["at28".into()]),
                ]),
            },
        )]),
        positions: vec![10_000, 28_000],
    };
    let make = |path: &ManeuverPath, exit_fraction| {
        let z = if path.entry_edge_id.ends_with("_0") {
            0.0
        } else {
            3.3
        };
        let source_exit = if staggered && path.exit_edge_id == "sumo:C_1" {
            12.0
        } else {
            10.0
        };
        let last = source_exit + (50.0 - source_exit) * exit_fraction;
        let points = (0..=((last + 10.) * 4.) as usize)
            .map(|step| [-10.0 + step as f64 / 4.0, 0.0, z])
            .collect();
        JunctionReplacement {
            curves: Vec::new(),
            path_id: path.id.clone(),
            entry: JunctionStation {
                chord: 0,
                fraction: 1.0,
            },
            exit: JunctionStation {
                chord: 0,
                fraction: exit_fraction,
            },
            points,
            motorway_taper: false,
            stop_setback_mm: None,
            sweep_surface: Some(std::array::from_fn(|_| {
                vec![[-21., -8.], [22., -8.], [22., 11.], [-21., 11.]]
            })),
        }
    };
    let no_arrivals = Arrivals::default();
    let compile = |direction, fractions: Option<[f64; 2]>, arrivals| {
        let trial_source = JunctionTrialSource {
            arrivals,
            phase_authority: &[],
            pinned_layout: true,
            source_controls: Default::default(),
        };
        let (plan, window_baseline) = if let Some(fractions) = fractions {
            let plan = FullJunctionRegeneration {
                replacements: traffic
                    .maneuver_paths
                    .iter()
                    .map(|path| {
                        let lane = usize::from(path.entry_edge_id.ends_with("_1"));
                        make(path, fractions[lane])
                    })
                    .collect(),
                gap: None,
            };
            let baseline =
                SourceWindowBaseline::collect((&traffic, &spatial), trial_source, direction)?;
            (plan, baseline)
        } else {
            let planner = NetworkRegenerationSource {
                network: &network,
                topology: &topology,
                requests: &requests,
                signals: &traffic.signals,
                source: trial_source,
                gap: None,
                surveyed: None,
            };
            let (plan, baseline) = planner.plan(
                direction,
                (&traffic, &spatial),
                &ReadbackFindings::default(),
            )?;
            assert!(plan.replacements.iter().all(|replacement| {
                replacement.entry.fraction == 1.0 && replacement.exit.fraction == 0.0
            }));
            (plan, baseline)
        };
        let source = FullJunctionSource {
            trial_source,
            window_baseline: &window_baseline,
            network: &network,
            welds: &[],
            requests: (&requests, false),
            findings: &mut ReadbackFindings::default(),
        };
        compile_full_network(plan, &traffic, &spatial, &internal, source, direction)
    };
    let lanes: Vec<_> = traffic
        .lane_graph
        .edges
        .iter()
        .filter(|lane| lane.road.as_deref() == Some("C"))
        .collect();
    for direction in [
        GeometryDirectionProfile::Balanced2Deg,
        GeometryDirectionProfile::Compact5Deg,
    ] {
        if staggered {
            let (artifact, cuts, _) = compile(direction, Some([0.0; 2]), &no_arrivals).unwrap();
            let revision = checked_revision(&artifact.network_lfca).unwrap();
            assert!(read(&revision, &cuts, &lanes, profiles).unwrap().is_empty());
            let error = compile(direction, Some([0.05, 0.0]), &no_arrivals)
                .err()
                .expect("candidate introduced lane-change windows");
            assert_eq!(
                error.model_fault().map(|(fault, _)| fault),
                Some(crate::ModelFault::LaneChangeWindowAdded),
                "{error}"
            );
            continue;
        }
        for arrivals in [&no_arrivals, &arrivals] {
            let (artifact, cuts, _) = compile(direction, None, arrivals).unwrap();
            for lane in &lanes {
                let emitted: Vec<_> = cuts
                    .lane(&lane.id)
                    .iter()
                    .filter(|cut| cut.is_arrival)
                    .map(|cut| cut.position_mm)
                    .collect();
                assert_eq!(emitted, arrivals.positions);
            }
            let revision = checked_revision(&artifact.network_lfca).unwrap();
            // 到达切点前后均须核对整份车型表，不能只核对参与让行的路径。
            let check = |input: &TrafficPackage| {
                super::super::verify_published_sizes(
                    &revision,
                    &artifact.profiles_lfps,
                    input,
                    cuts.count(),
                )
            };
            let mut changed = traffic.clone();
            changed.vehicle_profiles.reverse();
            check(&changed).unwrap();
            // 即使长宽与前后悬都不变，跟车交接也依赖最终制品里的最小车距。
            let original_gap = changed.vehicle_profiles[0].min_gap;
            changed.vehicle_profiles[0].min_gap += 0.001;
            assert!(check(&changed).is_err());
            changed.vehicle_profiles[0].min_gap = original_gap;
            changed.vehicle_profiles[0].length += 0.001;
            assert!(check(&changed).is_err());
            changed.vehicle_profiles.pop();
            assert!(check(&changed).is_err());
            let windows = read(&revision, &cuts, &lanes, profiles).unwrap();
            assert_eq!(windows.len(), profiles.len() * 2);
            for (pair, coverage) in windows {
                assert_ne!(pair[0], pair[1]);
                assert_eq!(coverage.intervals.len(), 1);
                assert_eq!(coverage.intervals[0].lo, 2);
                assert_eq!(coverage.intervals[0].hi, 39_998);
                assert!(!coverage.intervals[0].open_end);
            }
            for crop in [[0.05, 0.0], [0.05; 2], [0.00625; 2]] {
                let error = compile(direction, Some(crop), arrivals)
                    .err()
                    .expect("lost source window");
                assert_eq!(
                    error.model_fault().map(|(fault, _)| fault),
                    Some(crate::ModelFault::LaneChangeWindowLost),
                    "{error}"
                );
            }
        }
    }
}

#[test]
#[ignore = "requires pinned LuST"]
fn fixed_lust_736_preserves_windows() {
    let root = std::path::PathBuf::from(std::env::var_os("LUST_SOURCE_DIR").expect("source"));
    let fixed = prepare_verified_lust_inputs(&root).unwrap();
    let profiles = VehicleProfiles::read_verified(fixed.source(), Delivery::Executable).unwrap();
    let mut network = parse_sumo_network_xml(fixed.net_xml()).unwrap();
    let roads = ["-30542#1", "-31320#0", ":-736_0"];
    network
        .edges
        .retain(|edge| roads.contains(&edge.id.as_str()));
    network
        .lanes
        .retain(|lane| roads.contains(&lane.edge_id.as_str()));
    network.connections.retain(|connection| {
        roads.contains(&connection.from_edge_id.as_str())
            && roads.contains(&connection.to_edge_id.as_str())
    });
    network.junctions.retain(|junction| junction.id == "-736");
    network.tl_logics.clear();
    assert_eq!(network.connections.len(), 4);
    assert!(network.connections.iter().all(|link| link.tl_id.is_none()));
    let topology = normalize_junctions(&network, &StubWeldGate::Unrestricted).unwrap();
    assert_eq!(topology.maneuver_paths.len(), 2);
    let requests = RequestBindings::new(&network, &topology);
    let (traffic, spatial, internal) = source_models(&network, &topology, profiles.rows());
    let arrivals = Arrivals::default();
    let source = JunctionTrialSource {
        arrivals: &arrivals,
        phase_authority: &[],
        pinned_layout: true,
        source_controls: Default::default(),
    };
    let planner = NetworkRegenerationSource {
        network: &network,
        topology: &topology,
        requests: &requests,
        signals: &traffic.signals,
        source,
        gap: None,
        surveyed: None,
    };
    for direction in [
        GeometryDirectionProfile::Balanced2Deg,
        GeometryDirectionProfile::Compact5Deg,
    ] {
        let (plan, baseline) = planner
            .plan(
                direction,
                (&traffic, &spatial),
                &ReadbackFindings::default(),
            )
            .unwrap();
        assert_eq!(baseline.required_extents().len(), 2);
        for replacement in &plan.replacements {
            assert_eq!(
                replacement.entry,
                JunctionStation {
                    chord: 0,
                    fraction: 1.0
                }
            );
            assert_eq!(
                replacement.exit,
                JunctionStation {
                    chord: 0,
                    fraction: 0.0
                }
            );
        }
        let (artifact, cuts, _) = compile_full_network(
            plan,
            &traffic,
            &spatial,
            &internal,
            FullJunctionSource {
                trial_source: source,
                window_baseline: &baseline,
                network: &network,
                welds: &[],
                requests: (&requests, false),
                findings: &mut ReadbackFindings::default(),
            },
            direction,
        )
        .unwrap();
        let revision = checked_revision(&artifact.network_lfca).unwrap();
        let lanes: Vec<_> = traffic
            .lane_graph
            .edges
            .iter()
            .filter(|lane| lane.road.as_deref() == Some("-30542#1"))
            .collect();
        let windows = read(&revision, &cuts, &lanes, profiles.rows()).unwrap();
        assert_eq!(windows.len(), profiles.rows().len() * 2);
        for coverage in windows.values() {
            assert_eq!(coverage.intervals.len(), 1);
            assert_eq!(
                (coverage.intervals[0].lo, coverage.intervals[0].hi),
                (2, 71_998)
            );
        }
    }
}

fn source_models(
    network: &SumoNetwork,
    topology: &NormalizedTopology,
    profiles: &[VehicleProfile],
) -> (TrafficPackage, SpatialPackage, HashSet<String>) {
    let origin = network.location.canonical_origin().unwrap();
    let traffic = TrafficPackage {
        format_version: "0.8",
        units: Units {
            distance: "meter",
            time: "second",
        },
        lane_graph: LaneGraph {
            edges: network
                .lanes
                .iter()
                .map(|lane| LaneEdge {
                    id: lane.laneflow_id(),
                    length: lane.length.to_f64().unwrap(),
                    speed_limit: lane.speed.to_f64().unwrap(),
                    road: (!lane.function_internal).then(|| lane.edge_id.clone()),
                    index: lane.index,
                    width: lane
                        .width
                        .map_or(crate::output::emit::SUMO_LANE_WIDTH_METERS, |value| {
                            value.to_f64().unwrap()
                        }),
                    passenger: lane.passenger,
                })
                .collect(),
        },
        junctions: topology.junctions.clone(),
        movements: topology.movements.clone(),
        maneuver_paths: topology.maneuver_paths.clone(),
        vehicle_profiles: profiles.to_vec(),
        signals: Signals {
            stop_lines: vec![],
            maneuver_gates: vec![],
            groups: vec![],
            controllers: vec![],
        },
        parking: Parking {
            areas: vec![],
            spaces: vec![],
        },
        dropped_point_stub_edges: 0,
    };
    let spatial = SpatialPackage {
        format_version: "0.1",
        frame_id: crate::sumo::LUST_FRAME_ID.into(),
        edges: network
            .lanes
            .iter()
            .map(|lane| SpatialEdge {
                traffic_edge_id: lane.laneflow_id(),
                centerline: Centerline {
                    points: lane
                        .shape
                        .iter()
                        .map(|&p| network.location.canonical_point(origin, p).unwrap())
                        .collect(),
                },
                source_end_before_weld: None,
            })
            .collect(),
    };
    let internal = network
        .lanes
        .iter()
        .filter(|lane| lane.function_internal)
        .map(|lane| lane.laneflow_id())
        .collect::<HashSet<_>>();
    (traffic, spatial, internal)
}
