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

    let slope = libm::tan(3.6_f64.to_radians());
    // C_0 的 18° 折点正在到达位置上。按常规半径倒圆后，圆弧离折点约 62 mm，超出到达点的
    // 50 mm 上限，原程序上建立不了站位对应；半径更小的严格候选离折点不到 40 mm。
    // 折点之前另有五个共线点。5.05 m 的共线点离 5.151 m 的到达位置 101 mm，不足发射规则
    // 给切点留的 102 mm：候选在入选前按同一项调整，把到达站位设为折点并移去这个
    // 共线点。登记、发射和读回用的都是调整后的程序。
    let bend = 18_f64.to_radians();
    let corner = 48.787;
    let after_bend = |meters: f64| {
        [
            corner + meters * libm::cos(bend),
            0.,
            meters * libm::sin(bend),
        ]
    };
    let collinear = [5.05, 10., 20., 30., 40.].map(|x| [x, 0., 0.]);
    let lanes = [
        (
            "sumo:A_0",
            Some("A"),
            vec![[-20., 0., -20. * slope], [-5., 0., -5. * slope]],
        ),
        ("sumo::J_0_0", None, vec![[-5., 0., -5. * slope], [0.; 3]]),
        (
            "sumo:C_0",
            Some("C"),
            std::iter::once([0.; 3])
                .chain(collinear)
                .chain([[corner, 0., 0.], after_bend(120. - corner)])
                .collect(),
        ),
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
                .map(|(id, road, points)| LaneEdge {
                    id: (*id).to_owned(),
                    length: points
                        .windows(2)
                        .map(|w| libm::hypot(w[1][0] - w[0][0], w[1][2] - w[0][2]))
                        .sum(),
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
            .map(|(id, _, points)| SpatialEdge {
                traffic_edge_id: (*id).to_owned(),
                centerline: Centerline {
                    points: points.clone(),
                },
                source_end_before_weld: None,
            })
            .collect(),
    };
    let vehicle = "compact-clamp-163";
    let local_position = station_mm(arrival_key(vehicle), 120_000).unwrap();
    assert_eq!(f64::from(local_position), corner * 1_000.);
    let position = local_position + removed_mm;
    let length_mm = 120_000 + removed_mm;
    let beside_knot = "veh-650";
    let beside_knot_mm = station_mm(arrival_key(beside_knot), 120_000).unwrap();
    assert_eq!(beside_knot_mm, 5_151);
    let mut expected = vec![beside_knot_mm + removed_mm, position];
    let mut requests = BTreeMap::from([
        (beside_knot_mm + removed_mm, vec![beside_knot.to_owned()]),
        (position, vec![vehicle.to_owned()]),
    ]);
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
    let compile = |arrival_selection: Option<&mut Programs>| {
        compile_network_lfca_inner(
            &traffic,
            &spatial,
            None,
            &internal,
            &arrivals,
            false,
            CompileGeometry {
                direction,
                requests: None,
                arrival_selection,
                regeneration: Some(RegeneratedGeometry {
                    curves: &HashMap::new(),
                    source_parts: &source_parts,
                    original_arrival_geometry: &original_arrival_geometry,
                    arrivals_selected: false,
                    yield_policy: None,
                }),
            },
        )
    };
    // 按发射规则得到的原程序在 18° 折点处的到达位置上建立不了站位对应。
    let native = geom::repair_curve(
        &spatial.edges[2].centerline.points,
        geom::Corners::Rounded,
        None,
        None,
        None,
        None,
    )
    .unwrap();
    let interval = [
        f64::from(removed_mm) / 1_000.,
        f64::from(length_mm) / 1_000.,
    ];
    let fractions = arrival::arrival_fractions(&arrivals.roads["C"].vehicles_at, interval);
    assert_eq!(fractions.len(), expected.len());
    assert!(
        arrival::StationMap::locate(&spatial.edges[2], &native.program, 0., fractions).is_none()
    );

    let mut selected = Programs::new();
    let (artifacts, cuts) = compile(Some(&mut selected)).unwrap();
    assert!(selected.contains_key(lane_id));
    // 选定的程序已经调整过：到达站位是折点，5.05 m 的共线点已移去。发射不再改动它。
    let chosen = geom::recovery::line_points(&selected[lane_id].repaired.program).unwrap();
    let has_knot = |x: f64| chosen.iter().any(|p| libm::hypot(p[0] - x, p[2]) < 1e-6);
    assert!(has_knot(5.151) && !has_knot(5.05) && has_knot(10.));
    assert_eq!(
        artifacts.geometry_recovery.keys().collect::<Vec<_>>(),
        [lane_id]
    );
    // 不带入已选程序的调用也按同一规则选定。
    let (again, again_cuts) = compile(None).unwrap();
    assert_eq!(again.network_lfca, artifacts.network_lfca);
    assert!(again_cuts.lane(lane_id) == cuts.lane(lane_id));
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
        let expected = if local_m <= corner {
            [local_m, 0., 0.]
        } else {
            after_bend(local_m - corner)
        };
        assert!(
            libm::hypot(f64::from(p.x) - expected[0], f64::from(p.z) - expected[2]) <= 0.05,
            "{} mm published at ({}, {})",
            cut.position_mm,
            p.x,
            p.z
        );
        for geometry in [head, following] {
            assert!(geometry.segments().iter().all(|s| s.length_meters > 0.1));
        }
    }
}

// 以下三项测试的出口车道在中点有 2° 的折点，倒圆后圆弧的折点落在到达点 100 mm 以内。
// 发射时把到达站位设为折点并移去这些折点，两档都直接编译，不产生恢复记录。
// 直线车道没有内部折点，不出现这种冲突。

/// 到达片段的毫米长度。来源折线全长 27.796 m，到达点在其中点。
fn arrival_fragment_mm(lfca: &[u8], lane: &str) -> u32 {
    use crate::convert::{arrival::cut_key, routes::compiled};
    let revision = compiled::checked_revision(lfca).unwrap();
    let ordinal = compiled::edge_ordinal(&revision, &cut_key(lane, 13_895)).unwrap();
    revision.traffic().lane_lengths_millimetres()[ordinal.index()]
}

#[test]
fn an_arrival_beside_a_rounded_corner_publishes_with_its_sibling_arrivals() {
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
                <lane id="C_0" index="0" speed="3" length="27.79" shape="8005.41,9513.88 8008.378,9500.303 8010.87,9486.63"/>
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
    // C_1 和 C_2 相距 4 m 时各用自己的参考线，相距 3 m 时共用走廊。两种情形和两档都发布。
    for profile in [Compact5Deg, Balanced2Deg] {
        for sibling_x in [8024, 8023] {
            let result = run(profile, sibling_x).unwrap().topology;
            assert!(result.geometry_recovery.is_empty());
            assert!((13_893..=13_903).contains(&arrival_fragment_mm(&result.network_lfca, "C_0")));
            for lane in ["C_1", "C_2"] {
                assert_eq!(arrival_fragment_mm(&result.network_lfca, lane), 13_895);
            }
        }
    }
}

#[test]
fn lanes_with_the_same_corner_each_take_the_arrival_as_a_knot() {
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
            lanes.push_str(&format!(r#"<lane id="C_{i}" index="{i}" speed="3" length="27.79" shape="{}.41,9513.88 {}.378,9500.303 {}.87,9486.63"/>"#,8005+shift,8008+shift,8010+shift));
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
    // 两条车道在同一站位旁各有折点，逐条设为折点，互不依赖；同路有无第三条车道都一样。
    for profile in [Compact5Deg, Balanced2Deg] {
        for extra in [false, true] {
            let result = run(profile, extra).unwrap().topology;
            assert!(result.geometry_recovery.is_empty());
            for lane in ["C_0", "C_1"] {
                assert!(
                    (13_893..=13_903).contains(&arrival_fragment_mm(&result.network_lfca, lane))
                );
            }
        }
    }
}

#[test]
fn arrivals_beside_corners_publish_on_two_roads_of_one_controller() {
    // 两条独立道路的出口车道形状相同，各在折点旁有一个到达站位。
    // 两条道路是否由同一控制器控制，都不影响各自的发射。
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
                <edge id="{exit}" from="J" to="Z{i}"><lane id="{exit}_0" index="0" speed="3" length="27.79" shape="8005.41,9513.88 8008.378,9500.303 8010.87,9486.63"/></edge>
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
            &TopologyConvertOptions {
                direction_profile: laneflow_compiler::GeometryDirectionProfile::Compact5Deg,
                ..Default::default()
            },
            ReportSource::unverified_unknown(),
        )
    };
    let a = ("h66789c1:1", "C");
    let b = (second.as_str(), "E");
    for (controlled, demand) in [
        (true, &[a][..]),
        (true, &[b][..]),
        (false, &[a, b][..]),
        (true, &[a, b][..]),
    ] {
        let result = run(controlled, demand).unwrap().topology;
        assert!(result.geometry_recovery.is_empty());
        for (_, road) in demand {
            let lane = format!("{road}_0");
            assert!((13_893..=13_903).contains(&arrival_fragment_mm(&result.network_lfca, &lane)));
        }
    }
}
