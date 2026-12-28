use crate::{
    convert::{
        arrival::{Arrivals, MIN_ARRIVAL_MM, arrival_key, station_mm},
        population::PopulationRecord,
    },
    sumo::{ExactDecimal, SumoNetwork, vtype::SumoVType},
};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default)]
struct Road {
    length_mm: u32,
    raw: BTreeSet<u32>,
    cuts: BTreeSet<u32>,
}

/// 首尾边界和相邻的不同来源切点之间的完整间隔。
fn spans(positions: &BTreeSet<u32>, length_mm: u32) -> impl Iterator<Item = u32> + '_ {
    let starts = std::iter::once(0).chain(positions.iter().copied());
    positions
        .iter()
        .copied()
        .chain([length_mm])
        .zip(starts)
        .map(|(end, start)| end - start)
}

fn millimetres(metres: ExactDecimal) -> u32 {
    // 精确乘 1000；秒换算毫秒使用相同的十进制操作。
    let scaled = metres
        .to_strict_positive_millis()
        .expect("positive integral source millimetres");
    u32::try_from(scaled).expect("source length fits u32")
}

pub(super) fn check_source_stations(
    network: &SumoNetwork,
    records: &[PopulationRecord],
    vtypes: &[SumoVType],
) {
    let mut roads: BTreeMap<_, _> = network
        .lanes
        .iter()
        .filter(|lane| !lane.function_internal && lane.index == 0)
        .map(|lane| {
            (
                lane.edge_id.as_str(),
                Road {
                    length_mm: millimetres(lane.length),
                    ..Road::default()
                },
            )
        })
        .collect();

    let mut near_starts = Vec::new();
    let planned = Arrivals::from_population(network, records).unwrap();
    for (rank, record) in records.iter().enumerate() {
        let id = &record.vehicle_id;
        let end = record
            .road_edge_ids
            .last()
            .expect("selected DUE has a last road");
        let road = roads.get_mut(end.as_str()).expect("destination lane zero");
        let key = arrival_key(id);
        let cut = station_mm(key, road.length_mm)
            .unwrap_or_else(|| panic!("no source cell for {id} on {end}"));
        let requested = &planned.roads[end];
        assert_eq!(requested.length_mm, road.length_mm);
        assert_eq!(planned.positions[rank], cut);
        assert!(requested.vehicles_at[&cut].contains(id));
        let raw = u32::try_from((u128::from(key >> 11) * u128::from(road.length_mm)) >> 53)
            .expect("source draw fits its lane");
        if cut < MIN_ARRIVAL_MM {
            // 只有整条道路都不够远时才取这样的位置，而且取的是最末一格。
            assert_eq!(Some(cut), station_mm(u64::MAX, road.length_mm), "{id}");
            near_starts.push(end.as_str());
        }
        road.raw.insert(raw);
        road.cuts.insert(cut);
    }
    let mut destinations = 0;
    let mut cuts = 0;
    let mut short_raw_spans = 0;
    let mut short_raw_roads = 0;
    let mut min_span = u32::MAX;
    for road in roads.values().filter(|r| !r.cuts.is_empty()) {
        destinations += 1;
        cuts += road.cuts.len();
        let short = spans(&road.raw, road.length_mm)
            .filter(|&span| span <= 100)
            .count();
        short_raw_spans += short;
        short_raw_roads += usize::from(short > 0);
        min_span = min_span.min(
            spans(&road.cuts, road.length_mm)
                .min()
                .expect("road has spans"),
        );
    }
    assert_eq!(records.len(), 10_000, "fixed population");
    assert_eq!(planned.roads.len(), 2_501);
    assert_eq!(
        planned
            .roads
            .values()
            .map(|r| r.vehicles_at.len())
            .sum::<usize>(),
        9_897
    );
    assert_eq!(
        (destinations, cuts),
        (2_501, 9_897),
        "destination roads and distinct source cuts"
    );
    assert_eq!(
        (short_raw_roads, short_raw_spans),
        (53, 67),
        "raw draws at most 100 mm apart, including endpoints"
    );
    assert_eq!(min_span, 101, "minimum source span in millimetres");
    let near_roads: BTreeSet<_> = near_starts.iter().copied().collect();
    assert_eq!(
        (near_roads.len(), near_starts.len()),
        (31, 46),
        "destination roads shorter than the minimum distance and their trips"
    );
    let envelopes: BTreeMap<_, _> = vtypes
        .iter()
        .map(|v| {
            let length = v
                .length
                .checked_add(v.min_gap)
                .expect("vehicle length plus gap");
            (v.id.as_str(), millimetres(length))
        })
        .collect();
    let short_starts = records
        .iter()
        .filter(|record| {
            let road = &roads[record.road_edge_ids[0].as_str()];
            let first_span = road.cuts.first().copied().unwrap_or(road.length_mm);
            first_span < envelopes[record.type_id.as_str()]
        })
        .count();
    assert_eq!(
        short_starts, 11,
        "first source fragment shorter than the departure envelope"
    );
}

/// 保留这辆入选车的完整 DUE 道路序列和原始车道，单独编译其所在道路。
/// 在同一修订上按此车原始车型登记并步进至来源终点。
pub(super) fn check_isolated_source_trip(
    network: &SumoNetwork,
    records: &[PopulationRecord],
    vehicles: &[crate::sumo::DueVehicle],
    profiles: &crate::convert::profiles::VehicleProfiles,
) {
    use crate::{
        convert::{
            executable_demand::install_world,
            routes::compiled::{checked_revision, edge_ordinal},
            topology::{TopologyConvertOptions, convert_static_with_due},
        },
        output::{emit::LUST_NAMESPACE, geom::ReportSource, pipeline::build_manifest_toml},
        read_route_catalog,
    };
    use laneflow_runtime::{TickInput, VehicleSpawnInput, VehicleStatus, WorldPolicySelection};
    use laneflow_static_contract::{EntityKind, VehicleProfileId};

    let record = &records[3_317];
    assert_eq!(record.vehicle_id, "h27802c1:1");
    assert_eq!(record.type_id, "passenger1");
    assert_eq!(record.road_edge_ids, ["--32338"]);
    assert_eq!(
        (record.source_file_ordinal, record.source_vehicle_ordinal),
        (0, 38_535)
    );
    let vehicle = vehicles.iter().find(|v| v.id == record.vehicle_id).unwrap();
    let road = &record.road_edge_ids[0];
    let slice = SumoNetwork {
        location: network.location.clone(),
        edges: vec![network.edge(road).unwrap().clone()],
        lanes: network
            .lanes
            .iter()
            .filter(|lane| &lane.edge_id == road)
            .cloned()
            .collect(),
        junctions: vec![],
        connections: vec![],
        tl_logics: vec![],
    };
    let data = convert_static_with_due(
        &slice,
        &[],
        profiles,
        std::slice::from_ref(vehicle),
        &TopologyConvertOptions::default(),
        ReportSource::unverified_unknown(),
    )
    .unwrap();
    let bytes = data.routes_toml.as_ref().unwrap();
    // 从全人口取出的原始 rank 一直携带到验收输出；隔离网络只覆盖这一条行程。
    let audit = crate::audit::audit_population(
        &slice,
        &[],
        profiles,
        std::slice::from_ref(record),
        &TopologyConvertOptions::default(),
        ReportSource::unverified_unknown(),
        crate::RouteAuditHost::default(),
    )
    .unwrap();
    assert!(audit.all_registered());
    let audit = serde_json::to_value(audit).unwrap();
    assert_eq!(
        audit["network_lfca_sha256"],
        crate::output::digest::sha256_digest(&data.topology.network_lfca)
    );
    assert_eq!(audit["selected"], 1);
    let row = &audit["rows"][0];
    assert_eq!(row["population_rank"], 3_317);
    assert_eq!(row["vehicle_id"], "h27802c1:1");
    assert_eq!(row["source_file_ordinal"], 0);
    assert_eq!(row["source_vehicle_ordinal"], 38_535);
    assert_eq!(row["expansion"]["status"], "expanded");
    assert_eq!(row["registration"]["status"], "registered");
    let table: toml::Table = toml::from_slice(bytes).unwrap();
    let selected = &table["records"][0];
    assert_eq!(
        selected["vehicle_profile_id"].as_str(),
        Some("sumo:passenger1")
    );
    assert_eq!(
        selected["source_vehicle_ordinal"].as_integer(),
        Some(38_535)
    );
    assert_eq!(
        selected["arrival"]["reference_lane_id"].as_str(),
        Some("--32338_0")
    );
    assert_eq!(
        selected["arrival"]["reference_length_mm"].as_integer(),
        Some(129_150)
    );
    assert_eq!(
        selected["arrival"]["position_mm"].as_integer(),
        Some(60_128)
    );
    let revision = checked_revision(&data.topology.network_lfca).unwrap();
    let catalog = read_route_catalog(
        &revision,
        &data.topology.profiles_lfps,
        &build_manifest_toml(&data, false).unwrap(),
        bytes,
    )
    .unwrap();
    let input = &catalog[selected["route_id"].as_str().unwrap()];
    let target = edge_ordinal(&revision, "sumo:arrival.2d2d33323333385f30.60128").unwrap();
    assert_eq!(input.edges(), [target]);
    assert_eq!(
        revision.traffic().lane_lengths_millimetres()[target.index()],
        60_129
    );
    let mut world = install_world(
        &revision,
        crate::output::emit::test_profiles(&data.topology.profiles_lfps),
        WorldPolicySelection::NotRequired,
        16,
    );
    let route = world.register_route(input.clone()).unwrap();
    let stable = laneflow_compiler::derive_canonical_stable_id_v1(
        EntityKind::VehicleProfile,
        LUST_NAMESPACE,
        &record.type_id,
    )
    .unwrap();
    let profile = crate::output::emit::test_profiles(&data.topology.profiles_lfps)
        .ordinal(VehicleProfileId::from_untyped(stable))
        .unwrap();
    let vehicle = world
        .spawn_vehicle(VehicleSpawnInput::new(profile, route, 0, 5_000, 0))
        .unwrap();
    for _ in 0..2_000 {
        world.step(TickInput::new(16)).unwrap();
        if world.vehicle(vehicle).unwrap().status() == VehicleStatus::Completed {
            break;
        }
    }
    let final_state = world.vehicle(vehicle).unwrap();
    assert_eq!(final_state.status(), VehicleStatus::Completed);
    assert_eq!(final_state.progress_mm(), 60_129);
}
