use std::{ops::Range, sync::Arc};

use laneflow_compiler::GeometryDirectionProfile;
use laneflow_static_network::{SharedNetworkRevision, SpatialBuildOption};

use crate::{
    catalog::registration_input,
    convert::{
        arrival::{arrival_key, cut_key, station_mm},
        routes::compiled::{checked_revision_with_spatial, edge_ordinal, profile_class},
    },
    output::model::{PopulationTableRecord, Route},
    sumo::parse_sumo_network_xml,
};

use super::{
    DueVehicle, ReportSource, StaticConversionArtifacts, TopologyConvertOptions, VehicleProfiles,
    convert_static_with_due,
};

const NETWORK: &str = include_str!("../../../tests/fixtures/minimal/shared-lane-cuts.net.xml");

fn trip(road_ids: &[&str], positions: Range<u32>, lane_length: u32) -> (DueVehicle, u32) {
    let terminal = road_ids.last().unwrap();
    let (id, station) = (0..1_000)
        .map(|index| format!("opposite-cuts-{terminal}-{index}"))
        .map(|id| {
            let station = station_mm(arrival_key(&id), lane_length).unwrap();
            (id, station)
        })
        .find(|(_, station)| positions.contains(station))
        .expect("source arrival in the intended interval");
    (
        DueVehicle {
            id,
            type_id: "passenger1".to_owned(),
            depart: "28800".parse().unwrap(),
            road_edge_ids: road_ids.iter().map(|&id| id.to_owned()).collect(),
            depart_pos: Some("random".to_owned()),
            random_arrival_on_any_lane: true,
            source_file_ordinal: 0,
            source_vehicle_ordinal: 0,
        },
        station,
    )
}

fn verify_arrival(
    result: &StaticConversionArtifacts,
    lane: &str,
    source_start_x: f64,
    arrival: u32,
) -> Arc<SharedNetworkRevision> {
    let revision = checked_revision_with_spatial(
        &result.topology.network_lfca,
        SpatialBuildOption::RetainAvailable,
    )
    .unwrap();
    let terminal = edge_ordinal(&revision, &cut_key(lane, arrival)).unwrap();
    let index = revision.spatial().unwrap().lane_pose().unwrap();
    let point = index
        .lane_geometry(terminal)
        .unwrap()
        .points()
        .last()
        .unwrap();
    let source_x = source_start_x + f64::from(arrival) / 1_000.0;
    assert!((f64::from(point.x) - source_x).abs() < 0.05);
    let routes: toml::Table = toml::from_slice(result.routes_toml.as_deref().unwrap()).unwrap();
    let records: Vec<PopulationTableRecord> = routes["records"].clone().try_into().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].arrival.position_mm, arrival);
    let catalog: Vec<Route> = routes["routes"].clone().try_into().unwrap();
    let class = profile_class(&revision, "sumo:passenger1").unwrap();
    registration_input(&revision, &catalog[0], [class]).unwrap();
    revision
}

#[test]
fn regeneration_cuts_the_lane_shared_by_adjacent_junctions() {
    // 两侧道路各偏开 0.7 m。渐变段约长 16.8 m，超出 8 m 路口的部分由进出车道平分，两个
    // 路口各占用共用车道约 4.4 m。
    let network = parse_sumo_network_xml(
        &NETWORK
            .replace("-58,0 -28,0", "-58,0.7 -28,0.7")
            .replace("-28,0 -20,0", "-28,0.7 -20,0")
            .replace("20,0 28,0", "20,0 28,0.7")
            .replace("28,0 58,0", "28,0.7 58,0.7"),
    )
    .unwrap();
    let profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../tests/fixtures/minimal/vtypes.add.xml"
    ))
    .unwrap();
    let short = parse_sumo_network_xml(
        &NETWORK
            .replace(
                "length=\"40\" speed=\"5\" shape=\"-20,0 20,0\"",
                "length=\"0.08\" speed=\"5\" shape=\"-0.04,0 0.04,0\"",
            )
            .replace(
                "length=\"8\" speed=\"5\" shape=\"-28,0 -20,0\"",
                "length=\"27.96\" speed=\"5\" shape=\"-28,0 -0.04,0\"",
            )
            .replace(
                "length=\"8\" speed=\"5\" shape=\"20,0 28,0\"",
                "length=\"27.96\" speed=\"5\" shape=\"0.04,0 28,0\"",
            ),
    )
    .unwrap();
    let (through, east_arrival) = trip(&["west", "ab", "east"], 20_000..24_000, 30_000);
    let (local, shared_arrival) = trip(&["west", "ab"], 19_850..20_150, 40_000);
    for direction_profile in [
        GeometryDirectionProfile::Balanced2Deg,
        GeometryDirectionProfile::Compact5Deg,
    ] {
        let options = TopologyConvertOptions {
            regenerate_junction_geometry: true,
            direction_profile,
            ..TopologyConvertOptions::default()
        };
        let convert = |source, vehicle| {
            convert_static_with_due(
                source,
                &[],
                &profiles,
                std::slice::from_ref(vehicle),
                &options,
                ReportSource::unverified_unknown(),
            )
        };
        let result = convert(&network, &through).unwrap();
        let revision = verify_arrival(&result, "east_0", 28.0, east_arrival);
        assert_eq!(revision.traffic().maneuvers().maneuver_path_count(), 2);
        let edge = edge_ordinal(&revision, "ab_0").unwrap();
        let kept_mm = revision.traffic().lane_lengths_millimetres()[edge.index()];
        assert!((31_150..31_250).contains(&kept_mm), "{kept_mm}");
        let index = revision.spatial().unwrap().lane_pose().unwrap();
        let lane = index.lane_geometry(edge).unwrap();
        let [first, last] =
            [lane.points().first(), lane.points().last()].map(|point| f64::from(point.unwrap().x));
        assert!((-15.65..-15.55).contains(&first), "{first}");
        assert!((15.55..15.65).contains(&last), "{last}");

        // 共用车道自身也可作为真实终点，使用原绝对站位。
        let result = convert(&network, &local).unwrap();
        verify_arrival(&result, "ab_0", -20.0, shared_arrival);

        // 共用车道剩余的一段短于规范弦下限时，仍按原规则拒绝。
        let error = convert(&short, &through).unwrap_err();
        assert_eq!(
            error.rejection(),
            (
                crate::RejectionCode::LaneNotEmittable,
                vec!["sumo:ab_0".to_owned()]
            ),
            "{error}"
        );
    }
}

#[test]
fn arrival_next_to_a_source_vertex_keeps_the_downstream_connection() {
    let profiles = VehicleProfiles::explicit_xml(include_str!(
        "../../../tests/fixtures/minimal/vtypes.add.xml"
    ))
    .unwrap();
    let (local, arrival) = trip(&["west", "ab"], 19_850..20_150, 40_000);
    // 在到达点下游给共用车道加一个来源折点，落在到达点与下游路口的接点之间。
    let convert = |offset_mm: u32, lateral: f64, direction_profile| {
        let vertex = -20.0 + f64::from(arrival + offset_mm) / 1_000.0;
        let network = parse_sumo_network_xml(&NETWORK.replace(
            "shape=\"-20,0 20,0\"",
            &format!("shape=\"-20,0 -5,0 {vertex},{lateral} 5,0 20,0\""),
        ))
        .unwrap();
        convert_static_with_due(
            &network,
            &[],
            &profiles,
            std::slice::from_ref(&local),
            &TopologyConvertOptions {
                regenerate_junction_geometry: true,
                direction_profile,
                ..TopologyConvertOptions::default()
            },
            ReportSource::unverified_unknown(),
        )
    };
    for direction_profile in [
        GeometryDirectionProfile::Balanced2Deg,
        GeometryDirectionProfile::Compact5Deg,
    ] {
        // 折点在 101 mm 之外，不需要调整。
        let clear = convert(150, 0.0, direction_profile).unwrap();
        verify_arrival(&clear, "ab_0", -20.0, arrival);
        assert!(clear.topology.geometry_recovery.is_empty());

        // 折点距到达点 60 mm：发射时把到达站位设为折点并移去这个折点，不产生恢复记录。
        // 折点共线时车道形状不变；偏出连线 20 mm 时，它离新折线不到 1 mm。
        for lateral in [0.0, 0.02] {
            let adjusted = convert(60, lateral, direction_profile).unwrap();
            verify_arrival(&adjusted, "ab_0", -20.0, arrival);
            assert!(adjusted.topology.geometry_recovery.is_empty());
        }
    }
}
