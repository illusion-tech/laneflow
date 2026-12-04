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
