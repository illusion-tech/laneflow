use crate::convert::{
    arrival::{arrival_key, station_mm},
    profiles::VehicleProfiles,
    topology::{TopologyConvertOptions, convert_static_from_inputs},
};
use crate::output::geom::ReportSource;

#[test]
fn regeneration_restores_unmapped_true_arrival_on_an_independent_external_lane() {
    check_unmapped_external_arrival(0);
}

#[test]
fn regeneration_restores_absolute_true_arrivals_after_trimming_an_external_lane() {
    check_unmapped_external_arrival(20_000);
}

fn check_unmapped_external_arrival(removed_mm: u32) {
    use super::*;
    use crate::output::emit::junction_regeneration::SourcePart;
    use crate::{
        convert::{
            arrival::{DestinationRoad, cut_key},
            routes::compiled::{checked_revision_with_spatial, edge_ordinal},
        },
        output::model::{
            Centerline, Junction, LaneGraph, ManeuverPath, Movement, Parking, Signals, SpatialEdge,
            Units,
        },
        sumo::net::{Crossing, PassengerAccess},
    };
    use laneflow_static_network::SpatialBuildOption;

    let slope = 3.6_f64.to_radians().tan();
    let lanes = [
        (
            "sumo:A_0",
            Some("A"),
            [-20., 0., -20. * slope],
            [-5., 0., -5. * slope],
        ),
        ("sumo::J_0_0", None, [-5., 0., -5. * slope], [0.; 3]),
        ("sumo:C_0", Some("C"), [0.; 3], [120., 0., 0.]),
    ];
    let profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../../tests/fixtures/minimal/vtypes.add.xml"
    ))
    .unwrap();
    let traffic = TrafficPackage {
        format_version: "0.8",
        units: Units {
            distance: "meter",
            time: "second",
        },
        lane_graph: LaneGraph {
            edges: lanes
                .iter()
                .map(|(id, road, start, end)| LaneEdge {
                    id: (*id).to_owned(),
                    length: f64::hypot(end[0] - start[0], end[2] - start[2]),
                    speed_limit: 8.,
                    road: road.map(str::to_owned),
                    index: 0,
                    width: 3.2,
                    passenger: PassengerAccess {
                        allowed: true,
                        change_left: Crossing::Allowed,
                        change_right: Crossing::Allowed,
                    },
                })
                .collect(),
        },
        junctions: vec![Junction {
            id: "sumo:J".to_owned(),
        }],
        movements: vec![Movement {
            id: "sumo:J:movement".to_owned(),
            junction_id: "sumo:J".to_owned(),
            from_road_edge_id: "A".to_owned(),
            to_road_edge_id: "C".to_owned(),
        }],
        maneuver_paths: vec![ManeuverPath {
            id: "sumo:J:maneuver".to_owned(),
            movement_id: "sumo:J:movement".to_owned(),
            entry_edge_id: "sumo:A_0".to_owned(),
            internal_edge_ids: vec!["sumo::J_0_0".to_owned()],
            exit_edge_id: "sumo:C_0".to_owned(),
        }],
        vehicle_profiles: profiles.rows().to_vec(),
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
        frame_id: LUST_FRAME_ID.to_owned(),
        edges: lanes
            .iter()
            .map(|(id, _, a, b)| SpatialEdge {
                traffic_edge_id: (*id).to_owned(),
                centerline: Centerline {
                    points: vec![*a, *b],
                },
                source_end_before_weld: None,
            })
            .collect(),
    };
    let vehicle = "compact-clamp-163";
    let local_position = station_mm(arrival_key(vehicle), 120_000).unwrap();
    assert_eq!(local_position, 48_787);
    let position = local_position + removed_mm;
    let length_mm = 120_000 + removed_mm;
    let mut expected = vec![position];
    let mut requests = BTreeMap::from([(position, vec![vehicle.to_owned()])]);
    let lane_id = "sumo:C_0";
    let mut source_parts = BTreeMap::new();
    let mut original_arrival_geometry = BTreeMap::new();
    if removed_mm != 0 {
        let from_m = f64::from(removed_mm) / 1_000.;
        let to_m = f64::from(length_mm) / 1_000.;
        source_parts.insert(
            lane_id.to_owned(),
            SourcePart {
                lane: lane_id.to_owned(),
                from_m,
                to_m,
            },
        );
        let mut original = spatial.edges[2].clone();
        original.centerline.points[0][0] = -from_m;
        original_arrival_geometry.insert(lane_id.to_owned(), (to_m, original));
        requests.insert(removed_mm / 2, vec!["trimmed-away".to_owned()]);
        requests.insert(removed_mm, vec!["splice-position".to_owned()]);
        let near_end = length_mm - 1_000;
        requests.insert(near_end, vec!["near-end".to_owned()]);
        expected.push(near_end);
    }
    let arrivals = Arrivals {
        positions: requests.keys().copied().collect(),
        roads: BTreeMap::from([(
            "C".to_owned(),
            DestinationRoad {
                reference_lane: "C_0".to_owned(),
                length_mm,
                vehicles_at: requests,
            },
        )]),
    };
    let internal = HashSet::from(["sumo::J_0_0".to_owned()]);
    let direction = GeometryDirectionProfile::Balanced2Deg;
    let (baseline, baseline_cuts) = compile_with_arrivals(
        &traffic, &spatial, &internal, &arrivals, false, direction, None,
    )
    .unwrap();
    assert!(baseline_cuts.lane("sumo:C_0").is_empty());
    let baseline =
        crate::convert::routes::compiled::checked_revision(&baseline.network_lfca).unwrap();
    let key = cut_key("C_0", position);
    assert!(edge_ordinal(&baseline, &key).is_none());

    let mut selected = Programs::new();
    let (artifacts, cuts) = compile_network_lfca_inner(
        &traffic,
        &spatial,
        None,
        &internal,
        &arrivals,
        false,
        CompileGeometry {
            direction,
            requests: None,
            arrival_selection: Some(&mut selected),
            regeneration: Some(RegeneratedGeometry {
                curves: &HashMap::new(),
                source_parts: &source_parts,
                original_arrival_geometry: &original_arrival_geometry,
                yield_policy: None,
            }),
        },
    )
    .unwrap();
    assert!(selected.contains_key(lane_id));
    let rows = cuts.lane(lane_id);
    assert!(rows.iter().all(|cut| cut.is_arrival));
    assert_eq!(
        rows.iter().map(|cut| cut.position_mm).collect::<Vec<_>>(),
        expected
    );
    let revision =
        checked_revision_with_spatial(&artifacts.network_lfca, SpatialBuildOption::RetainAvailable)
            .unwrap();
    let poses = revision.spatial().unwrap().lane_pose().unwrap();
    let tail = edge_key(lane_id);
    for (index, cut) in rows.iter().enumerate() {
        assert_eq!(cut.key, cut_key("C_0", cut.position_mm));
        let ordinal = edge_ordinal(&revision, &cut.key).unwrap();
        let next_key = rows.get(index + 1).map_or(tail.as_str(), |next| &next.key);
        let next = edge_ordinal(&revision, next_key).unwrap();
        assert_eq!(revision.traffic().successors(ordinal), Some(&[next][..]));
        let head = poses.lane_geometry(ordinal).unwrap();
        let following = poses.lane_geometry(next).unwrap();
        let p = head.points().last().unwrap();
        assert_eq!(Some(p), following.points().first());
        let local_m = f64::from(cut.position_mm - removed_mm) / 1_000.;
        assert!(f64::hypot(f64::from(p.x) - local_m, f64::from(p.z)) <= 0.05);
        for geometry in [head, following] {
            assert!(geometry.segments().iter().all(|s| s.length_meters > 0.1));
        }
    }
}

#[test]
fn compact_preserves_sibling_arrivals_and_rejects_a_partially_shared_road() {
    use crate::convert::{arrival::cut_key, routes::compiled};
    use laneflow_compiler::GeometryDirectionProfile::{Balanced2Deg, Compact5Deg};

    let profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../../tests/fixtures/minimal/vtypes.add.xml"
    ))
    .unwrap();
    let run = |direction_profile, sibling_x: u32| {
        let xml = format!(
            r#"<net version="0.27"><location netOffset="-285448.66,-5492398.13" convBoundary="0.00,0.00,13613.76,11455.04"/>
            <edge id="A" from="X" to="J"><lane id="A_0" index="0" speed="3" length="120" shape="7983.332782155,9636.914939965 8004.526911286,9518.801397599"/></edge>
            <edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" speed="3" length="5" shape="8004.526911286,9518.801397599 8005.41,9513.88"/></edge>
            <edge id="C" from="J" to="Z">
                <lane id="C_0" index="0" speed="3" length="27.79" shape="8005.41,9513.88 8010.87,9486.63"/>
                <lane id="C_1" index="1" width="3" speed="3" length="28" shape="8020,9514 8020,9486"/>
                <lane id="C_2" index="2" width="3" speed="3" length="28" shape="{sibling_x},9514 {sibling_x},9486"/>
            </edge>
            <junction id="X" type="dead_end" incLanes="" intLanes=""/>
            <junction id="J" type="priority" incLanes="A_0" intLanes=":J_0_0"/>
            <junction id="Z" type="dead_end" incLanes="C_0 C_1 C_2" intLanes=""/>
            <connection from="A" to="C" fromLane="0" toLane="0" via=":J_0_0"/>
            <connection from=":J_0" to="C" fromLane="0" toLane="0"/>
        </net>"#
        );
        let due = r#"<routes><vehicle id="h66789c1:1" type="passenger1" depart="28800" departPos="random" arrivalPos="random"><route edges="C"/></vehicle></routes>"#;
        convert_static_from_inputs(
            &xml,
            "<additional/>",
            &profiles,
            [due, "<routes/>", "<routes/>"],
            &TopologyConvertOptions {
                direction_profile,
                ..Default::default()
            },
            ReportSource::unverified_unknown(),
        )
    };
    let result = run(Compact5Deg, 8024).unwrap().topology;
    assert_eq!(result.geometry_recovery.len(), 1);
    assert!(result.geometry_recovery.contains_key("sumo:C_0"));
    let revision = compiled::checked_revision(&result.network_lfca).unwrap();
    for lane in ["C_0", "C_1", "C_2"] {
        assert!(compiled::edge_ordinal(&revision, &cut_key(lane, 13_895)).is_some());
    }
    // C_0 的形状不变。3 m 间距使 C_1 和 C_2 共用走廊，整路必须拒绝。
    for (profile, x) in [(Balanced2Deg, 8024), (Compact5Deg, 8023)] {
        let message = run(profile, x).unwrap_err().to_string();
        assert!(
            message.contains("DegenerateSegment") || message.contains("ApproximationNotConverged"),
            "{message}"
        );
    }
}

#[test]
fn paired_midpoints_require_exactly_two_independent_lanes_and_compact_profile() {
    use crate::convert::{arrival::cut_key, routes::compiled};
    use laneflow_compiler::GeometryDirectionProfile::{Balanced2Deg, Compact5Deg};
    let profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../../tests/fixtures/minimal/vtypes.add.xml"
    ))
    .unwrap();
    let run = |direction_profile, extra_lane: bool| {
        let mut xml = String::from(
            r#"<net version="0.27"><location netOffset="-285448.66,-5492398.13" convBoundary="0.00,0.00,13613.76,11455.04"/>"#,
        );
        let mut lanes = String::new();
        for i in 0..2 {
            let shift = i * 10;
            xml.push_str(&format!(r#"
                <edge id="A{i}" from="X{i}" to="J"><lane id="A{i}_0" index="0" speed="3" length="120" shape="{}.332782155,9636.914939965 {}.526911286,9518.801397599"/></edge>
                <edge id=":J_{i}" function="internal"><lane id=":J_{i}_0" index="0" speed="3" length="5" shape="{}.526911286,9518.801397599 {}.41,9513.88"/></edge>
                <junction id="X{i}" type="dead_end" incLanes="" intLanes=""/>
                <connection from="A{i}" to="C" fromLane="0" toLane="{i}" via=":J_{i}_0"/>
                <connection from=":J_{i}" to="C" fromLane="0" toLane="{i}"/>
            "#,7983+shift,8004+shift,8004+shift,8005+shift));
            lanes.push_str(&format!(r#"<lane id="C_{i}" index="{i}" speed="3" length="27.79" shape="{}.41,9513.88 {}.87,9486.63"/>"#,8005+shift,8010+shift));
        }
        let third = if extra_lane {
            lanes.push_str(
                r#"<lane id="C_2" index="2" speed="3" length="28" shape="8040,9514 8040,9486"/>"#,
            );
            " C_2"
        } else {
            ""
        };
        xml.push_str(&format!(
            r#"<edge id="C" from="J" to="Z">{lanes}</edge>
            <junction id="J" type="priority" incLanes="A0_0 A1_0" intLanes=":J_0_0 :J_1_0"/>
            <junction id="Z" type="dead_end" incLanes="C_0 C_1{third}" intLanes=""/></net>"#
        ));
        let due = r#"<routes><vehicle id="h66789c1:1" type="passenger1" depart="28800" departPos="random" arrivalPos="random"><route edges="C"/></vehicle></routes>"#;
        convert_static_from_inputs(
            &xml,
            "<additional/>",
            &profiles,
            [due, "<routes/>", "<routes/>"],
            &TopologyConvertOptions {
                direction_profile,
                ..Default::default()
            },
            ReportSource::unverified_unknown(),
        )
    };
    let result = run(Compact5Deg, false).unwrap().topology;
    let revision = compiled::checked_revision(&result.network_lfca).unwrap();
    for i in 0..2 {
        let raw = format!("C_{i}");
        let super::RecoveryMeasurement::Arrival { arrival_knot } =
            &result.geometry_recovery[&format!("sumo:{raw}")].measurement
        else {
            panic!("missing arrival evidence")
        };
        assert_eq!(arrival_knot.paired_lane, Some(format!("sumo:C_{}", 1 - i)));
        assert!(compiled::edge_ordinal(&revision, &cut_key(&raw, 13_895)).is_some());
    }
    for (profile, extra) in [(Balanced2Deg, false), (Compact5Deg, true)] {
        let error = run(profile, extra).unwrap_err().to_string();
        assert!(
            error.contains("DegenerateSegment") || error.contains("ApproximationNotConverged"),
            "{error}"
        );
    }
}

#[test]
fn independent_cut_repairs_accumulate_and_joint_controller_repairs_require_a_witness() {
    // 两条独立道路各有同一方向约束，相同中点切分分别可修。加入同一控制器后，
    // 每条道路的资格都须验证另一条的受控机动，单条提案不能恢复该控制器。
    let profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../../tests/fixtures/minimal/vtypes.add.xml"
    ))
    .unwrap();
    let second = (0..10000)
        .map(|i| format!("arrival-{i}"))
        .find(|id| station_mm(arrival_key(id), 27_790) == Some(13_895))
        .unwrap();
    let run = |controlled: bool, roads: &[(&str, &str)]| {
        let mut xml = String::from(
            r#"<net version="0.27"><location netOffset="-285448.66,-5492398.13" convBoundary="0.00,0.00,13613.76,11455.04"/>"#,
        );
        let mut due = String::from("<routes>");
        for (i, (entry, exit)) in [("A", "C"), ("B", "E")].into_iter().enumerate() {
            let gate = if controlled {
                format!(r#"tl="J" linkIndex="{i}""#)
            } else {
                String::new()
            };
            xml.push_str(&format!(r#"
                <edge id="{entry}" from="X{i}" to="J"><lane id="{entry}_0" index="0" speed="3" length="120" shape="7983.332782155,9636.914939965 8004.526911286,9518.801397599"/></edge>
                <edge id=":J_{i}" function="internal"><lane id=":J_{i}_0" index="0" speed="3" length="5" shape="8004.526911286,9518.801397599 8005.41,9513.88"/></edge>
                <edge id="{exit}" from="J" to="Z{i}"><lane id="{exit}_0" index="0" speed="3" length="27.79" shape="8005.41,9513.88 8010.87,9486.63"/></edge>
                <junction id="X{i}" type="dead_end" incLanes="" intLanes=""/><junction id="Z{i}" type="dead_end" incLanes="{exit}_0" intLanes=""/>
                <connection from="{entry}" to="{exit}" fromLane="0" toLane="0" via=":J_{i}_0" {gate}/>
                <connection from=":J_{i}" to="{exit}" fromLane="0" toLane="0"/>
            "#));
        }
        let signal = if controlled {
            r#"<tlLogic id="J" type="static" programID="1" offset="0"><phase duration="30" state="GG"/><phase duration="30" state="rr"/></tlLogic>"#
        } else {
            ""
        };
        let kind = if controlled {
            "traffic_light"
        } else {
            "priority"
        };
        xml.push_str(&format!(r#"<junction id="J" type="{kind}" incLanes="A_0 B_0" intLanes=":J_0_0 :J_1_0"/>{signal}</net>"#));
        for (i, (id, road)) in roads.iter().enumerate() {
            due.push_str(&format!(r#"<vehicle id="{id}" type="passenger1" depart="{}" departPos="random" arrivalPos="random"><route edges="{road}"/></vehicle>"#,28800+i));
        }
        due.push_str("</routes>");
        convert_static_from_inputs(
            &xml,
            &format!("<additional>{signal}</additional>"),
            &profiles,
            [&due, "<routes/>", "<routes/>"],
            &TopologyConvertOptions::default(),
            ReportSource::unverified_unknown(),
        )
    };
    let a = ("h66789c1:1", "C");
    let b = (second.as_str(), "E");
    for demand in [a, b] {
        let result = run(true, &[demand]).unwrap();
        assert_eq!(result.topology.geometry_recovery.len(), 1);
    }
    let both = run(false, &[a, b]).unwrap();
    assert_eq!(both.topology.geometry_recovery.len(), 2);
    let message = run(true, &[a, b]).unwrap_err().to_string();
    assert!(
        message.contains("ApproximationNotConverged") || message.contains("DegenerateSegment"),
        "{message}"
    );
}
