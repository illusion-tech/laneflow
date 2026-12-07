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
fn regeneration_reselects_overlapping_shared_lane_cuts() {
    let network = parse_sumo_network_xml(NETWORK).unwrap();
    // 所有测试车型共用同一车身，使两端的首选接点都是车道中点。
    let profiles_xml = include_str!("../../../tests/fixtures/minimal/vtypes.add.xml");
    let profiles_xml = ["4.5", "5.5", "6.0", "7.0"]
        .into_iter()
        .fold(profiles_xml.to_owned(), |xml, length| {
            xml.replace(&format!("length=\"{length}\""), "length=\"5.0\"")
        });
    let profiles = VehicleProfiles::explicit_xml(&profiles_xml).unwrap();
    let short = parse_sumo_network_xml(
        &NETWORK
            .replace(
                "length=\"20\" speed=\"5\" shape=\"-10,0 10,0\"",
                "length=\"0.08\" speed=\"5\" shape=\"-0.04,0 0.04,0\"",
            )
            .replace(
                "length=\"8\" speed=\"5\" shape=\"-18,0 -10,0\"",
                "length=\"17.96\" speed=\"5\" shape=\"-18,0 -0.04,0\"",
            )
            .replace(
                "length=\"8\" speed=\"5\" shape=\"10,0 18,0\"",
                "length=\"17.96\" speed=\"5\" shape=\"0.04,0 18,0\"",
            ),
    )
    .unwrap();
    let (through, east_arrival) = trip(&["west", "ab", "east"], 20_000..24_000, 30_000);
    let (local, shared_arrival) = trip(&["west", "ab"], 9_950..10_050, 20_000);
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
        let revision = verify_arrival(&result, "east_0", 18.0, east_arrival);
        assert_eq!(revision.traffic().maneuvers().maneuver_path_count(), 2);
        let edge = edge_ordinal(&revision, "ab_0").unwrap();
        assert_eq!(
            revision.traffic().lane_lengths_millimetres()[edge.index()],
            7_500
        );
        let index = revision.spatial().unwrap().lane_pose().unwrap();
        let lane = index.lane_geometry(edge).unwrap();
        assert!((f64::from(lane.points().first().unwrap().x) - (-2.5)).abs() < 0.001);
        assert!((f64::from(lane.points().last().unwrap().x) - 5.0).abs() < 0.001);

        // 共用车道自身也可作为真实终点，使用原绝对站位。
        let result = convert(&network, &local).unwrap();
        verify_arrival(&result, "ab_0", -10.0, shared_arrival);

        let error = convert(&short, &through).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("arrival and departure attachments overlap"),
            "{error}"
        );
    }
}
