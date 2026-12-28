use super::*;
use crate::config::SourceShapeRecovery;
use crate::convert::routes::compiled::{checked_revision_with_spatial, edge_ordinal};
use crate::convert::topology::{StaticConversionArtifacts, convert_static_from_inputs};

// B 全长 120 m，最后 2 m 折向 (3, 4)。到达点来自车辆身份，未手动指定切点。
// 折向后的 2 m 上有一个共线顶点，折点旁的弦因此不是端弦，基础规则放不下倒圆。
const NET: &str = r#"<net>
<location netOffset="0,0" convBoundary="-150,-50,150,50"/>
<edge id="A" from="X" to="J"><lane id="A_0" index="0" speed="3" length="30" shape="-35,0 -5,0"/></edge>
<edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" speed="3" length="5" shape="-5,0 0,0"/></edge>
<edge id="B" from="J" to="Z"><lane id="B_0" index="0" speed="3" length="120" shape="0,0 118,0 119.02,1.36 119.2,1.6"/></edge>
<junction id="X" type="dead_end" incLanes="" intLanes=""/>
<junction id="J" type="priority" incLanes="A_0" intLanes=":J_0_0"/>
<junction id="Z" type="dead_end" incLanes="B_0" intLanes=""/>
<connection from="A" to="B" fromLane="0" toLane="0" via=":J_0_0"/>
<connection from=":J_0" to="B" fromLane="0" toLane="0"/>
</net>"#;
const DUE: &str = r#"<routes><vehicle id="bend-100" type="passenger1" depart="28800" departPos="random" arrivalPos="random"><route edges="A B"/></vehicle></routes>"#;

fn convert(net: &str, due: &str, mode: SourceShapeRecovery) -> Result<StaticConversionArtifacts> {
    let profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../../../tests/fixtures/minimal/vtypes.add.xml"
    ))?;
    convert_static_from_inputs(
        net,
        "<additional/>",
        &profiles,
        [due, "<routes/>", "<routes/>"],
        &TopologyConvertOptions {
            source_shape_recovery: mode,
            ..Default::default()
        },
        geom::ReportSource::unverified_unknown(),
    )
}

#[test]
fn wide_bend_uses_remaining_budget_to_clear_a_fixed_neighbor() {
    let xml = include_str!("../../../../../tests/fixtures/minimal/external-clearance.net.xml");
    let net = parse_sumo_network_xml(xml).unwrap();
    let profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../../../tests/fixtures/minimal/vtypes.add.xml"
    ))
    .unwrap();
    let data = convert_network_topology_with_tll_and_profiles(
        &net,
        &[],
        profiles.rows(),
        &TopologyConvertOptions {
            direction_profile: GeometryDirectionProfile::Compact5Deg,
            source_shape_recovery: SourceShapeRecovery::Within50Cm,
            ..Default::default()
        },
        geom::ReportSource::unverified_unknown(),
    )
    .unwrap();
    let recovered = &data.geometry_recovery["sumo:B_0"];
    assert!(serde_json::to_value(&recovered.measurement).unwrap()["externalClearance"].is_object());
    let readback = recovered.shape_readback.as_ref().unwrap();
    let clearance = &readback.neighbors["sumo:C_0"];
    assert!(readback.deviation.upper_m <= 0.5);
    assert!(clearance.meetings.is_empty());
    assert!(clearance.source_clearance_m > 0.);
    assert!(clearance.published_clearance_m > 0.005, "{clearance:?}");
    assert!(!data.geometry_recovery.contains_key("sumo:C_0"));
    let revision = checked_revision_with_spatial(
        &data.network_lfca,
        laneflow_static_network::SpatialBuildOption::RetainAvailable,
    )
    .unwrap();
    for lane in ["sumo:B_0", "sumo:C_0"] {
        assert!(edge_ordinal(&revision, lane).is_some());
    }
}

#[test]
fn shape_recovery_keeps_the_actual_destination_within_five_centimetres() {
    let strict = convert(NET, DUE, SourceShapeRecovery::default())
        .expect_err("strict source shape must reject the short bend");
    assert_no_candidate(&strict, "sumo:B_0");

    let data = convert(NET, DUE, SourceShapeRecovery::Within50Cm).unwrap();
    let report = data.topology.geometry_recovery["sumo:B_0"]
        .shape_readback
        .as_ref()
        .unwrap();
    assert!(report.deviation.upper_m > 0.05 && report.deviation.upper_m <= 0.5);
    assert!(report.deviation.anchor_upper_m <= 0.05);
    assert_eq!(report.neighbors["sumo::J_0_0"].meetings.len(), 1);

    let revision = checked_revision_with_spatial(
        &data.topology.network_lfca,
        laneflow_static_network::SpatialBuildOption::RetainAvailable,
    )
    .unwrap();
    let routes = crate::read_route_catalog(
        &revision,
        &data.topology.profiles_lfps,
        &crate::output::pipeline::build_manifest_toml(&data, false).unwrap(),
        data.routes_toml.as_ref().unwrap(),
    )
    .unwrap();
    let cut = edge_ordinal(&revision, "sumo:arrival.425f30.15050").unwrap();
    let tail = edge_ordinal(&revision, "sumo:B_0").unwrap();
    assert_eq!(routes.len(), 1);
    assert_eq!(routes.values().next().unwrap().edges().last(), Some(&cut));
    let spatial = revision.spatial().unwrap();
    assert_eq!(
        spatial.direction_profile(),
        GeometryDirectionProfile::Balanced2Deg as u8
    );
    let poses = spatial.lane_pose().unwrap();
    let end = *poses.lane_geometry(cut).unwrap().points().last().unwrap();
    let start = poses.lane_geometry(tail).unwrap().points()[0];
    assert_eq!([start.x, start.y, start.z], [end.x, end.y, end.z]);
    let error_m = libm::hypot(
        libm::hypot(f64::from(end.x) - 15.05, f64::from(end.y)),
        f64::from(end.z),
    );
    assert!(error_m <= 0.05, "{error_m}");
}

#[test]
fn shape_recovery_rejects_an_actual_arrival_near_the_bend() {
    use crate::convert::arrival::{arrival_key, station_mm};
    // 同一条路，只改车辆身份。来源站位落在折点后 80 mm。
    assert_eq!(station_mm(arrival_key("bend-308"), 120_000), Some(118_080));
    let error = convert(
        NET,
        &DUE.replace("bend-100", "bend-308"),
        SourceShapeRecovery::Within50Cm,
    )
    .expect_err("the arrival anchor still requires five centimetres");
    assert_no_candidate(&error, "sumo:B_0");
}

#[test]
fn shape_recovery_checks_the_crossing_road_outside_the_maneuver() {
    let crossing = r#"<edge id="C" from="S" to="N"><lane id="C_0" index="0" speed="3" length="16" shape="110,-8 110,8"/></edge>
<junction id="S" type="dead_end" incLanes="" intLanes=""/>
<junction id="N" type="dead_end" incLanes="C_0" intLanes=""/>
</net>"#;
    let error = convert(
        &NET.replace("</net>", crossing),
        DUE,
        SourceShapeRecovery::Within50Cm,
    )
    .expect_err("the disconnected crossing road C must also be checked");
    let trial = error.cause().expect("last trial");
    assert_eq!(
        trial.check_fault(),
        Some((CheckFault::RecoveredOverlapNew, vec!["sumo:B_0"])),
        "{error}"
    );
    // 说明文字指明重叠的是哪条邻近车道。
    assert!(trial.to_string().contains("neighbor sumo:C_0"), "{error}");
}

/// 入口前缀已被裁去的出口车道选中 500 mm 来源偏差的候选时，候选资格、切点和读回都按到达
/// 站位在保留区间内的比例对应。B 的 20 m 来自原车道的 `removed_mm` 到 `removed_mm + 20 m`。
#[test]
fn shape_recovery_reads_back_absolute_arrivals_on_a_trimmed_lane() {
    use crate::convert::{
        arrival::{DestinationRoad, cut_key},
        junction::RequestBindings,
        topology::normalize_network,
    };
    use crate::output::emit::junction_regeneration::SourcePart;

    // 把 B 换成 20 m，直道上 1 m 和 10 m 处各有一个共线点。候选经过前一个点后才离开来源，
    // 所以按共同点分段对应和按全长比例对应得出的切点相差近 1 mm。这个候选按全长比例取得资格。
    let network = parse_sumo_network_xml(&NET.replace(
        r#"length="120" shape="0,0 118,0 119.02,1.36 119.2,1.6""#,
        r#"length="20" shape="0,0 1,0 10,0 18,0 19.02,1.36 19.2,1.6""#,
    ))
    .unwrap();
    let profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../../../tests/fixtures/minimal/vtypes.add.xml"
    ))
    .unwrap();
    let direction = GeometryDirectionProfile::Compact5Deg;
    let options = TopologyConvertOptions {
        direction_profile: direction,
        source_shape_recovery: SourceShapeRecovery::Within50Cm,
        ..Default::default()
    };
    let source = geom::ReportSource::unverified_unknown();
    let topology = normalize_network(&network, &options, &source).unwrap();
    let requests = RequestBindings::new(&network, &topology);
    let (converted, observed) = observe::capture(|| {
        convert_network_topology_with_tll_and_profiles(
            &network,
            &[],
            profiles.rows(),
            &options,
            source.clone(),
        )
    });
    converted.unwrap();
    let traffic = observed.traffic.unwrap();
    let spatial = SpatialPackage {
        frame_id: LUST_FRAME_ID.into(),
        format_version: "1",
        edges: observed
            .edges
            .into_iter()
            .zip(observed.inputs)
            .map(|((id, _), input)| SpatialEdge {
                traffic_edge_id: id,
                centerline: Centerline {
                    points: input.points,
                },
                source_end_before_weld: None,
            })
            .collect(),
    };
    let lane = "sumo:B_0";
    let retained = spatial
        .edges
        .iter()
        .find(|edge| edge.traffic_edge_id == lane)
        .unwrap();
    for removed_mm in [5_000, 20_000] {
        let [from_m, to_m] = [removed_mm, removed_mm + 20_000].map(|mm| f64::from(mm) / 1_000.);
        let mut original = retained.clone();
        original.centerline.points[0][0] -= from_m;
        // 前两个请求在裁去的前缀里和接缝上，不产生切点。
        let local_mm = [2_323, 12_000];
        let arrivals = Arrivals {
            positions: Vec::new(),
            roads: BTreeMap::from([(
                "B".to_owned(),
                DestinationRoad {
                    reference_lane: "B_0".to_owned(),
                    length_mm: removed_mm + 20_000,
                    vehicles_at: [removed_mm / 2, removed_mm]
                        .into_iter()
                        .chain(local_mm.map(|mm| removed_mm + mm))
                        .map(|mm| (mm, vec![format!("veh-{mm}")]))
                        .collect(),
                },
            )]),
        };
        let (artifacts, cuts) = compile_network_lfca_inner(
            &traffic,
            &spatial,
            None,
            &HashSet::from(["sumo::J_0_0".to_owned()]),
            &arrivals,
            false,
            CompileGeometry {
                direction,
                requests: Some((&requests, true)),
                arrival_selection: None,
                regeneration: Some(RegeneratedGeometry {
                    curves: &HashMap::new(),
                    source_parts: &BTreeMap::from([(
                        lane.to_owned(),
                        SourcePart {
                            lane: lane.to_owned(),
                            from_m,
                            to_m,
                        },
                    )]),
                    original_arrival_geometry: &BTreeMap::from([(
                        lane.to_owned(),
                        (to_m, original),
                    )]),
                    arrivals_selected: false,
                    yield_policy: None,
                }),
            },
        )
        .unwrap();
        let recovery = &artifacts.geometry_recovery[lane];
        assert!(recovery.measurement.source_deviation.is_some());
        let deviation = &recovery.shape_readback.as_ref().unwrap().deviation;
        assert!(deviation.upper_m > 0.05 && deviation.upper_m <= 0.5);
        assert!(deviation.anchor_upper_m <= 0.05);
        // 切点保留原车道的绝对站位，位置是保留区间内同一比例处的来源点。
        let revision = checked_revision_with_spatial(
            &artifacts.network_lfca,
            laneflow_static_network::SpatialBuildOption::RetainAvailable,
        )
        .unwrap();
        let poses = revision.spatial().unwrap().lane_pose().unwrap();
        let rows = cuts.lane(lane);
        assert_eq!(rows.len(), local_mm.len());
        for (cut, local_mm) in rows.iter().zip(local_mm) {
            assert!(cut.is_arrival);
            assert_eq!(cut.position_mm, removed_mm + local_mm);
            assert_eq!(cut.key, cut_key("B_0", cut.position_mm));
            assert!((cut.fraction - f64::from(local_mm) / 20_000.).abs() < 1e-12);
            let ordinal = edge_ordinal(&revision, &cut.key).unwrap();
            let end = *poses
                .lane_geometry(ordinal)
                .unwrap()
                .points()
                .last()
                .unwrap();
            let error_m = libm::hypot(
                libm::hypot(
                    f64::from(end.x) - f64::from(local_mm) / 1_000.,
                    f64::from(end.y),
                ),
                f64::from(end.z),
            );
            assert!(error_m <= 0.05, "{} mm: {error_m}", cut.position_mm);
        }
    }
}
