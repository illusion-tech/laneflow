use super::*;
use crate::config::SourceShapeRecovery;
use crate::convert::routes::compiled::{checked_revision_with_spatial, edge_ordinal};
use crate::convert::topology::{StaticConversionArtifacts, convert_static_from_inputs};

// B 全长 20 m，最后 2 m 折向 (3, 4)。到达点来自车辆身份，未手动指定切点。
const NET: &str = r#"<net>
<location netOffset="0,0" convBoundary="-50,-50,50,50"/>
<edge id="A" from="X" to="J"><lane id="A_0" index="0" speed="3" length="30" shape="-35,0 -5,0"/></edge>
<edge id=":J_0" function="internal"><lane id=":J_0_0" index="0" speed="3" length="5" shape="-5,0 0,0"/></edge>
<edge id="B" from="J" to="Z"><lane id="B_0" index="0" speed="3" length="20" shape="0,0 18,0 19.2,1.6"/></edge>
<junction id="X" type="dead_end" incLanes="" intLanes=""/>
<junction id="J" type="priority" incLanes="A_0" intLanes=":J_0_0"/>
<junction id="Z" type="dead_end" incLanes="B_0" intLanes=""/>
<connection from="A" to="B" fromLane="0" toLane="0" via=":J_0_0"/>
<connection from=":J_0" to="B" fromLane="0" toLane="0"/>
</net>"#;
const DUE: &str = r#"<routes><vehicle id="车辆-1" type="passenger1" depart="28800" departPos="random" arrivalPos="random"><route edges="A B"/></vehicle></routes>"#;

fn convert(net: &str, due: &str, mode: SourceShapeRecovery) -> Result<StaticConversionArtifacts> {
    convert_profile(net, due, mode, GeometryDirectionProfile::Balanced2Deg)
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

fn convert_profile(
    net: &str,
    due: &str,
    mode: SourceShapeRecovery,
    direction_profile: GeometryDirectionProfile,
) -> Result<StaticConversionArtifacts> {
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
            direction_profile,
            ..Default::default()
        },
        geom::ReportSource::unverified_unknown(),
    )
}

#[test]
fn over_limit_native_road_uses_strict_candidate_and_keeps_real_arrival() {
    let net = NET
        .replace("0,0 18,0 19.2,1.6", "0,0 30,0 58,10")
        .replace("length=\"20\"", "length=\"60\"");
    let data = convert_profile(
        &net,
        DUE,
        SourceShapeRecovery::Within50Cm,
        GeometryDirectionProfile::Compact5Deg,
    )
    .unwrap();
    let edge = &data.topology.geometry_recovery["sumo:B_0"];
    let report = edge.shape_readback.as_ref().unwrap();
    let original = report.native_rejection.as_ref().unwrap();
    assert!(original.lower_m > 0.75 && original.upper_m < 0.76);
    assert!(report.deviation.upper_m <= 0.05);
    assert!(report.deviation.anchor_upper_m <= 0.05);
    assert_eq!(report.neighbors["sumo::J_0_0"].meetings.len(), 1);
    let revision = checked_revision_with_spatial(
        &data.topology.network_lfca,
        laneflow_static_network::SpatialBuildOption::RetainAvailable,
    )
    .unwrap();
    edge_ordinal(&revision, "sumo:arrival.425f30.6969").unwrap();
}

#[test]
fn native_qualification_requires_both_explicit_options() {
    let net = NET
        .replace("-35,0 -5,0", "-63,-10 -35,0 -5,0")
        .replace("length=\"30\"", "length=\"60\"")
        .replace("0,0 18,0 19.2,1.6", "0,0 20,0");
    for (mode, direction, changes) in [
        (
            SourceShapeRecovery::default(),
            GeometryDirectionProfile::Compact5Deg,
            false,
        ),
        (
            SourceShapeRecovery::Within50Cm,
            GeometryDirectionProfile::Balanced2Deg,
            false,
        ),
        (
            SourceShapeRecovery::Within50Cm,
            GeometryDirectionProfile::Compact5Deg,
            true,
        ),
    ] {
        let data = convert_profile(&net, DUE, mode, direction).unwrap();
        assert_eq!(
            data.topology.geometry_recovery.contains_key("sumo:A_0"),
            changes
        );
    }
}

#[test]
fn native_strict_replacement_checks_disconnected_neighbors() {
    let crossing = r#"<edge id="C" from="S" to="N"><lane id="C_0" index="0" speed="3" length="16" shape="30,-8 30,8"/></edge>
<junction id="S" type="dead_end" incLanes="" intLanes=""/>
<junction id="N" type="dead_end" incLanes="C_0" intLanes=""/>
</net>"#;
    let net = NET
        .replace("0,0 18,0 19.2,1.6", "0,0 30,0 58,10")
        .replace("length=\"20\"", "length=\"60\"")
        .replace("</net>", crossing);
    let error = convert_profile(
        &net,
        DUE,
        SourceShapeRecovery::Within50Cm,
        GeometryDirectionProfile::Compact5Deg,
    )
    .expect_err("the independent crossing road must be checked even for a 5 cm candidate")
    .to_string();
    assert!(
        error.contains("native LFCA replacement") && error.contains("sumo:C_0"),
        "{error}"
    );
}

#[test]
fn native_road_without_maneuvers_still_requires_a_replacement() {
    let road = r#"<edge id="C" from="S" to="N"><lane id="C_0" index="0" speed="3" length="60" shape="0,30 30,30 58,40"/></edge>
<junction id="S" type="dead_end" incLanes="" intLanes=""/>
<junction id="N" type="dead_end" incLanes="C_0" intLanes=""/>
</net>"#;
    let net = NET
        .replace("0,0 18,0 19.2,1.6", "0,0 20,0")
        .replace("</net>", road);
    let data = convert_profile(
        &net,
        DUE,
        SourceShapeRecovery::Within50Cm,
        GeometryDirectionProfile::Compact5Deg,
    )
    .unwrap();
    let report = data.topology.geometry_recovery["sumo:C_0"]
        .shape_readback
        .as_ref()
        .unwrap();
    assert!(report.native_rejection.as_ref().unwrap().lower_m > 0.5);
    assert!(report.deviation.upper_m <= 0.05);
}

#[test]
fn shape_recovery_keeps_the_actual_destination_within_five_centimetres() {
    let strict = convert(NET, DUE, SourceShapeRecovery::default())
        .expect_err("strict source shape must reject the short bend")
        .to_string();
    assert!(
        strict.contains("sumo:B_0") && strict.contains("candidate"),
        "{strict}"
    );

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
        &crate::output::pipeline::build_manifest_toml(&data, false).unwrap(),
        data.routes_toml.as_ref().unwrap(),
    )
    .unwrap();
    let cut = edge_ordinal(&revision, "sumo:arrival.425f30.2323").unwrap();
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
    let error_m = (f64::from(end.x) - 2.323)
        .hypot(f64::from(end.y))
        .hypot(f64::from(end.z));
    assert!(error_m <= 0.05, "{error_m}");
}

#[test]
fn shape_recovery_rejects_an_actual_arrival_near_the_bend() {
    use crate::convert::arrival::{arrival_key, station_mm};
    // 同一条路，只改车辆身份。来源站位落在折点后 80 mm。
    assert_eq!(station_mm(arrival_key("128"), 20_000), Some(18_080));
    let error = convert(
        NET,
        &DUE.replace("车辆-1", "128"),
        SourceShapeRecovery::Within50Cm,
    )
    .expect_err("the arrival anchor still requires five centimetres")
    .to_string();
    assert!(
        error.contains("no qualified candidate for \"sumo:B_0\""),
        "{error}"
    );
}

#[test]
fn shape_recovery_checks_the_crossing_road_outside_the_maneuver() {
    let crossing = r#"<edge id="C" from="S" to="N"><lane id="C_0" index="0" speed="3" length="16" shape="10,-8 10,8"/></edge>
<junction id="S" type="dead_end" incLanes="" intLanes=""/>
<junction id="N" type="dead_end" incLanes="C_0" intLanes=""/>
</net>"#;
    let error = convert(
        &NET.replace("</net>", crossing),
        DUE,
        SourceShapeRecovery::Within50Cm,
    )
    .expect_err("the disconnected crossing road C must also be checked")
    .to_string();
    assert!(error.contains("neighbor sumo:C_0: NewOverlap"), "{error}");
}
