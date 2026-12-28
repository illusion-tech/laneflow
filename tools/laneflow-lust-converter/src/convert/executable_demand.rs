use crate::{
    CheckFault, Result,
    convert::{
        profiles::VehicleProfiles,
        routes::compiled::checked_revision,
        topology::{StaticConversionArtifacts, TopologyConvertOptions, convert_static_from_inputs},
    },
    output::{
        digest::sha256_digest, emit::LUST_NAMESPACE, geom::ReportSource,
        pipeline::build_manifest_toml,
    },
    read_route_catalog,
};
use laneflow_compiler::derive_canonical_stable_id_v1;
use laneflow_runtime::{
    ExecutionConfig, RouteHandoffRequest, TickInput, TrafficWorld, VehicleSpawnInput,
    VehicleStatus, WorldConfigInput, WorldPolicySelection,
};
use laneflow_static_contract::{EntityKind, VehicleProfileId};
use laneflow_static_network::{SharedNetworkRevision, vehicle::GeometryWorkLimits};
use std::{num::NonZeroU32, sync::Arc};

const NET: &str = include_str!("../../tests/fixtures/minimal/lane-change.net.xml");
const VTYPES: &str = include_str!("../../tests/fixtures/minimal/vtypes.add.xml");
const TLL: &str = "<additional/>";
const STEP: u64 = super::DEFAULT_FIXED_DELTA_MS;
const DUE: &str = r#"<routes><vehicle id="commuter" type="passenger1" depart="28800" departPos="random" arrivalPos="random"><route edges="A B C"/></vehicle></routes>"#;

mod historical_layout;
mod terminal;

fn convert(net: &str, due: &str) -> Result<StaticConversionArtifacts> {
    convert_with_signals(net, TLL, due)
}

fn convert_with_signals(net: &str, tll: &str, due: &str) -> Result<StaticConversionArtifacts> {
    convert_with_options(net, tll, due, &TopologyConvertOptions::default())
}

fn convert_with_options(
    net: &str,
    tll: &str,
    due: &str,
    options: &TopologyConvertOptions,
) -> Result<StaticConversionArtifacts> {
    convert_static_from_inputs(
        net,
        tll,
        &VehicleProfiles::explicit_xml(VTYPES)?,
        [due, "<routes/>", "<routes/>"],
        options,
        ReportSource::xml_unverified(sha256_digest(net.as_bytes())),
    )
}

pub(super) fn install_world(
    revision: &Arc<SharedNetworkRevision>,
    profiles: std::sync::Arc<laneflow_static_network::CheckedParticipantProfileSet>,
    policy_selection: WorldPolicySelection,
    fixed_delta_time_ms: u64,
) -> TrafficWorld {
    crate::audit::world::install(
        revision,
        profiles,
        policy_selection,
        WorldConfigInput {
            vehicle_capacity: 2,
            route_capacity: 1,
            route_edge_occurrence_capacity: 16,
            route_conflict_occurrence_capacity: 8,
            fixed_delta_time_ms,
        },
    )
    .unwrap()
}

#[test]
fn source_demand_registers_and_drives_at_two_positions() {
    let artifacts = convert(NET, DUE).unwrap();
    let manifest = build_manifest_toml(&artifacts, false).unwrap();
    let catalog = artifacts.routes_toml.as_ref().unwrap();
    let doc: toml::Table = toml::from_slice(catalog).unwrap();
    let row = &doc["routes"][0];
    let ids: Vec<_> = row["edge_ids"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(
        ids,
        [
            "sumo:A_0",
            "sumo::J1_0_0",
            "sumo:B_0",
            "sumo:B_1",
            "sumo::J2_0_0",
            "sumo:arrival.435f30.15656"
        ]
    );
    assert_eq!(row["handoffs"][0]["source_index"].as_integer(), Some(2));
    let revision = checked_revision(&artifacts.topology.network_lfca).unwrap();
    let routes = read_route_catalog(
        &revision,
        &artifacts.topology.profiles_lfps,
        &manifest,
        catalog,
    )
    .unwrap();
    let input = &routes["sumo:route-0"];
    let stations = input.handoffs()[0].stations_mm;
    let profile_id =
        derive_canonical_stable_id_v1(EntityKind::VehicleProfile, LUST_NAMESPACE, "passenger1")
            .unwrap();
    let profile = crate::output::emit::test_profiles(&artifacts.topology.profiles_lfps)
        .ordinal(VehicleProfileId::from_untyped(profile_id))
        .unwrap();
    for (trigger, span, step_ms) in [
        (15_000, 25_000, STEP),
        (55_000, 25_000, STEP),
        (15_000, 30_000, 16),
        (55_000, 30_000, 16),
        (15_000, 35_000, STEP),
        (55_000, 35_000, STEP),
        (15_000, 30_000, 100),
    ] {
        let corner_case = (trigger, span, step_ms) == (15_000, 30_000, 16);
        let tick = TickInput::new(step_ms);
        let mut world = install_world(
            &revision,
            crate::output::emit::test_profiles(&artifacts.topology.profiles_lfps),
            WorldPolicySelection::NotRequired,
            step_ms,
        );
        let mut replay: Option<TrafficWorld> = None;
        let route = world.register_route(input.clone()).unwrap();
        let vehicle = world
            .spawn_vehicle(VehicleSpawnInput::new(profile, route, 0, 0, 0).with_open_entrance())
            .unwrap();
        let mut started = false;
        let mut front = false;
        let mut cleared = false;
        for _ in 0..6_000 {
            let state = world.vehicle(vehicle).unwrap();
            if !started && state.route_edge_index() == 2 && state.progress_mm() >= trigger {
                // 该车型的前保险杠距后轴 5.00 − 0.75 m。
                let rear = u64::from(state.progress_mm()) - 4_250;
                world
                    .step_with_route_handoffs(
                        tick,
                        &[RouteHandoffRequest {
                            vehicle,
                            route,
                            revision: revision.network_revision(),
                            source_index: 2,
                            station_window_mm: stations,
                            rear_stations_mm: [rear, rear + span],
                            speed_m_s: 3.0,
                            limits: GeometryWorkLimits::STANDARD,
                        }],
                    )
                    .unwrap();
                started = world.vehicle_route_handoffs(vehicle).next().is_some();
                assert!(started);
            } else {
                world.step(tick).unwrap();
            }
            let state = world.vehicle(vehicle).unwrap();
            let reservation = world.vehicle_route_handoffs(vehicle).next();
            if corner_case && reservation.is_some_and(|r| r.rear_travel_mm == 6_651) {
                assert_eq!(
                    (
                        state.route_edge_index(),
                        state.progress_mm(),
                        state.speed_mm_s()
                    ),
                    (2, 21_630, 2_991)
                );
            }
            front |= started && state.route_edge_index() == 3;
            cleared |= front && reservation.is_none();
            if let Some(other) = &mut replay {
                other.step(tick).unwrap();
                let digest = |w: &TrafficWorld| {
                    laneflow_runtime::deterministic_state_digest(&w.capture_snapshot().unwrap())
                        .unwrap()
                };
                assert_eq!(digest(other), digest(&world));
            } else if corner_case && reservation.is_some_and(|r| r.rear_travel_mm == 6_699) {
                replay = Some(restore_at_corner_contact(&mut world, vehicle));
            }
            if state.status() == VehicleStatus::Completed {
                break;
            }
        }
        let state = world.vehicle(vehicle).unwrap();
        assert!(started && front && cleared);
        assert_eq!(replay.is_some(), corner_case);
        assert_eq!(
            (
                state.status(),
                state.route_edge_index(),
                state.progress_mm()
            ),
            (VehicleStatus::Completed, 5, 15_656)
        );
    }
}

fn restore_at_corner_contact(
    world: &mut TrafficWorld,
    vehicle: laneflow_runtime::VehicleHandle,
) -> TrafficWorld {
    use laneflow_runtime::{SnapshotRestoreLimits, SpawnError, encode_lfrs, restore_lfrs};
    let view = world.committed_handoff_geometry(vehicle).unwrap().unwrap();
    assert_eq!(view.front_occurrence, 2);
    assert!(!view.front_handed_off);
    let [Some(source), Some(target)] = &view.footprint.sides else {
        panic!("车角可能触边时两侧均须受保护");
    };
    assert!(source.witness().is_some());
    assert!(target.witness().is_none());
    assert!(!target.has_passed_station(0));
    let state = world.vehicle(vehicle).unwrap();
    for (side, occurrence) in [(source, 2), (target, 3)] {
        let address = side.enclosure.addresses().next().unwrap();
        assert_eq!(
            address.edge,
            world.route_edges(state.route()).unwrap()[occurrence]
        );
        let other_front = address.progress_mm[1] + 1;
        let spawn = VehicleSpawnInput::new(
            state.profile(),
            state.route(),
            occurrence as u32,
            other_front,
            0,
        );
        assert_eq!(world.spawn_vehicle(spawn), Err(SpawnError::Overlap));
    }
    let snapshot = world.capture_snapshot().unwrap();
    let restored = restore_lfrs(
        &encode_lfrs(&snapshot),
        world.revision(),
        world.profiles().profile_set().clone(),
        world.committed_source().clone(),
        world.config(),
        ExecutionConfig::new(NonZeroU32::new(2).unwrap()),
        SnapshotRestoreLimits::new(16 << 20, 4 << 10),
    )
    .unwrap();
    let owner = restored
        .vehicle_handle(snapshot.vehicles()[0].snapshot_vehicle_id())
        .unwrap();
    let after = restored
        .world()
        .committed_handoff_geometry(owner)
        .unwrap()
        .unwrap();
    assert_eq!(after.footprint, view.footprint);
    restored.into_world()
}

/// 车辆 `commuter` 的路线因 `expected` 走不通。
fn assert_unresolved<T>(result: crate::Result<T>, expected: CheckFault) {
    let error = result.err().expect("the route has no passage");
    assert_eq!(
        error.check_fault(),
        Some((expected, vec!["commuter"])),
        "{error}"
    );
}

#[test]
fn source_direction_and_passenger_access_gate_lateral_transitions() {
    for attr in ["changeLeft=\"bus\"", "disallow=\"passenger\""] {
        let id = if attr.starts_with("change") {
            "B_0"
        } else {
            "B_1"
        };
        let net = NET.replace(
            &format!("id=\"{id}\" index"),
            &format!("id=\"{id}\" {attr} index"),
        );
        assert_unresolved(convert(&net, DUE), CheckFault::RoadTransitionForbidden);
    }
    let reverse_only = NET.replace("id=\"B_1\" index", "id=\"B_1\" changeRight=\"bus\" index");
    assert!(convert(&reverse_only, DUE).is_ok());
    let conditional = NET.replace(
        "id=\"B_0\" index",
        "id=\"B_0\" changeLeft=\"passenger\" index",
    );
    assert_unresolved(
        convert(&conditional, DUE),
        CheckFault::CrossingRuleUnrepresented,
    );
    // SUMO 0.26 的 3.30 m 中心间距与两个 3.20 m 车道的直接共边不同。
    for y in ["5730.82", "5731.72"] {
        let separated = NET.replace("5730.72", y);
        assert_unresolved(convert(&separated, DUE), CheckFault::LaneChangeUnmapped);
    }
    let short = NET.replace("length=\"120\"", "length=\"119\"");
    assert_unresolved(convert(&short, DUE), CheckFault::LaneChangeUnmapped);
}

#[test]
fn origin_lane_and_shared_catalog_follow_complete_demand() {
    let second = DUE
        .replace("commuter", "another")
        .replace("passenger1", "passenger2a");
    let due = DUE.replace("</routes>", second.strip_prefix("<routes>").unwrap());
    let data = convert(NET, &due.replace("A B C", "B C")).unwrap();
    assert_eq!((data.route_count, data.population_record_count), (2, 2));
    let table: toml::Table = toml::from_slice(data.routes_toml.as_ref().unwrap()).unwrap();
    let route = &table["routes"][0];
    assert_eq!(route["edge_ids"][0].as_str(), Some("sumo:B_1"));
    assert!(route["handoffs"].as_array().unwrap().is_empty());
    let same = convert(
        NET,
        &due.replace("A B C", "B C").replace("another", "same-16"),
    )
    .unwrap();
    assert_eq!((same.route_count, same.population_record_count), (1, 2));
    let error = convert(NET, &DUE.replace("A B C", "A B C B")).unwrap_err();
    assert_eq!(
        error.check_fault(),
        Some((CheckFault::RouteConnectionMissing, vec!["commuter"])),
        "{error}"
    );
    // 说明文字指明断在第几段道路。
    assert!(error.to_string().contains("road occurrence 2"), "{error}");
}

#[test]
fn catalog_checks_each_vehicle_body_on_a_shared_route() {
    // 同一个类别、车长和到达点。只有第二款车型超出道路所声明的车宽。
    let first = DUE
        .replace("A B C", "B C")
        .replace("passenger1", "passenger2a");
    let second = first
        .replace("commuter", "same-16")
        .replace("passenger2a", "passenger2b");
    let due = first.replace("</routes>", second.strip_prefix("<routes>").unwrap());
    let mut data = convert(NET, &due).unwrap();
    assert_eq!((data.route_count, data.population_record_count), (1, 2));
    let revision = checked_revision(&data.topology.network_lfca).unwrap();
    let (before, after) = VTYPES.split_once("passenger2b").unwrap();
    let after = after.replacen(
        r#"geometry.width_m" value="1.9""#,
        r#"geometry.width_m" value="2.1""#,
        1,
    );
    let wider = VehicleProfiles::explicit_xml(&format!("{before}passenger2b{after}")).unwrap();
    data.topology.profiles_lfps = crate::output::emit::compile_profiles(wider.rows()).unwrap();

    // 重新绑定目录和清单，使读取不能只依靠字节摘要发现错配。
    let profiles = crate::output::emit::test_profiles(&data.topology.profiles_lfps);
    let mut doc: toml::Table = toml::from_slice(data.routes_toml.as_deref().unwrap()).unwrap();
    doc["profile_set_id"] = format!("{:x}", profiles.id().as_digest()).into();
    data.routes_toml = Some(toml::to_string(&doc).unwrap().into_bytes());
    let manifest = build_manifest_toml(&data, false).unwrap();
    let error = read_route_catalog(
        &revision,
        &data.topology.profiles_lfps,
        &manifest,
        data.routes_toml.as_deref().unwrap(),
    )
    .unwrap_err();
    assert_eq!(
        error.check_fault(),
        Some((CheckFault::RouteCatalogInvalid, vec!["sumo:route-0"])),
        "{error}"
    );
    assert!(
        error.to_string().contains("invalid occurrence 0"),
        "{error}"
    );
}

#[test]
fn other_arrivals_shift_the_through_routes_window_to_its_final_occurrence() {
    let mut due = DUE.to_owned();
    for (id, roads) in [("1", "A"), ("veh_000001", "B")] {
        let trip = DUE
            .trim_start_matches("<routes>")
            .trim_end_matches("</routes>")
            .replace("commuter", id)
            .replace("A B C", roads);
        due = due.replace("</routes>", &format!("{trip}</routes>"));
    }
    let data = convert(NET, &due).unwrap();
    let revision = checked_revision(&data.topology.network_lfca).unwrap();
    let bytes = data.routes_toml.as_ref().unwrap();
    let table: toml::Table = toml::from_slice(bytes).unwrap();
    let record = table["records"]
        .as_array()
        .unwrap()
        .iter()
        .find(|record| record["vehicle_id"].as_str() == Some("commuter"))
        .unwrap();
    let routes = read_route_catalog(
        &revision,
        &data.topology.profiles_lfps,
        &build_manifest_toml(&data, false).unwrap(),
        bytes,
    )
    .unwrap();
    let input = &routes[record["route_id"].as_str().unwrap()];
    let edges = input.edges();
    let edge = |id| crate::convert::routes::compiled::edge_ordinal(&revision, id).unwrap();
    assert_eq!(
        edges[..3],
        [
            edge("sumo:arrival.415f30.33838"),
            edge("sumo:A_0"),
            edge("sumo::J1_0_0")
        ]
    );
    assert_eq!(
        edges[edges.len() - 2..],
        [edge("sumo::J2_0_0"), edge("sumo:arrival.435f30.15656")]
    );
    let [handoff] = input.handoffs() else {
        panic!("one necessary B0 to B1 crossing");
    };
    let index = handoff.source_index as usize;
    assert!(index >= 3);
    let relations = revision.traffic().relations();
    for (occurrence, tail) in [(index, "sumo:B_0"), (index + 1, "sumo:B_1")] {
        assert_eq!(
            relations.lane_edge_authoring_lane(edges[occurrence]),
            relations.lane_edge_authoring_lane(edge(tail))
        );
    }
    let mut world = install_world(
        &revision,
        crate::output::emit::test_profiles(&data.topology.profiles_lfps),
        WorldPolicySelection::NotRequired,
        STEP,
    );
    world.register_route(input.clone()).unwrap();
}

#[test]
fn destination_candidates_use_their_own_lengths_and_require_a_proven_mapping() {
    let location = NET
        .lines()
        .find(|line| line.starts_with("<location"))
        .unwrap();
    let net = format!(
        r#"<net>{location}<edge id="road" from="x" to="y">
        <lane id="curved" index="0" speed="3" length="120" shape="6806.88,5727.52 6901.122,5727.52 6923.429,5714.641"/>
        <lane id="straight" index="1" speed="3" length="100" shape="6806.88,5730.72 6916.88,5730.72"/>
        </edge></net>"#
    );
    // curved 的 30° 折点正好在到达点处（沿车道 94.242 m）。倒圆的圆弧在这里离来源折线
    // 约 0.17 m，超出到达点的 50 mm；折点以外的到达点不受影响。
    let due = DUE.replace("A B C", "road").replace("commuter", "1");
    let data = convert(&net, &due).unwrap();
    let bytes = data.routes_toml.as_ref().unwrap();
    let table: toml::Table = toml::from_slice(bytes).unwrap();
    let arrival = &table["records"][0]["arrival"];
    assert_eq!(arrival["reference_lane_id"].as_str(), Some("curved"));
    assert_eq!(arrival["reference_length_mm"].as_integer(), Some(120_000));
    assert_eq!(arrival["lane_id"].as_str(), Some("straight"));
    assert_eq!(arrival["position_mm"].as_integer(), Some(94_242));
    let revision = checked_revision(&data.topology.network_lfca).unwrap();
    let routes = read_route_catalog(
        &revision,
        &data.topology.profiles_lfps,
        &build_manifest_toml(&data, false).unwrap(),
        bytes,
    )
    .unwrap();
    let [target] = routes["sumo:route-0"].edges() else {
        panic!("single destination");
    };
    // 94.242 米的同一来源距离，按实际车道 100 米声明长度映到 110 米几何。
    assert_eq!(
        revision.traffic().lane_lengths_millimetres()[target.index()],
        103_666
    );
    let missing = net.replace("id=\"straight\"", "id=\"straight\" disallow=\"passenger\"");
    let error = convert(&missing, &due).unwrap_err();
    assert_eq!(
        error.check_fault().map(|(fault, _)| fault),
        Some(CheckFault::ArrivalStationUnmapped),
        "{error}"
    );
    // 说明文字给出没有映射的到达站位。
    assert!(error.to_string().contains("94242"), "{error}");
}

#[test]
fn source_declaration_order_preserves_selected_route_and_windows() {
    let mut declarations: Vec<_> = NET.lines().collect();
    let first_edge = declarations
        .iter()
        .position(|line| line.starts_with("<edge "))
        .unwrap();
    let last_edge = declarations
        .iter()
        .rposition(|line| line.starts_with("<edge "))
        .unwrap();
    declarations[first_edge..=last_edge].reverse();
    let first_connection = declarations
        .iter()
        .position(|line| line.starts_with("<connection "))
        .unwrap();
    let last_connection = declarations
        .iter()
        .rposition(|line| line.starts_with("<connection "))
        .unwrap();
    declarations[first_connection..=last_connection].reverse();
    let reordered = convert(&declarations.join("\n"), DUE).unwrap();
    assert_eq!(
        reordered.routes_toml,
        convert(NET, DUE).unwrap().routes_toml
    );
}

#[test]
fn catalog_checks_artifact_pair_identity_and_serial_station_order() {
    let road = NET
        .lines()
        .find(|l| l.starts_with("<edge id=\"B\""))
        .unwrap();
    let third_lane = r#"<lane id="B_2" index="2" speed="3" length="120" shape="6811.88,5733.92 6931.88,5733.92"/>"#;
    let third = road.replace("</edge>", &format!("{third_lane}</edge>"));
    let net = NET
        .replace("5730.72", "5733.92")
        .replace(&road.replace("5730.72", "5733.92"), &third)
        .replace(
            "from=\"B\" to=\"C\" fromLane=\"1\"",
            "from=\"B\" to=\"C\" fromLane=\"2\"",
        )
        .replace("incLanes=\"B_0 B_1\"", "incLanes=\"B_0 B_1 B_2\"");
    let data = convert(&net, DUE).unwrap();
    let revision = checked_revision(&data.topology.network_lfca).unwrap();
    let manifest = build_manifest_toml(&data, false).unwrap();
    let routes = data.routes_toml.as_ref().unwrap();
    let good =
        read_route_catalog(&revision, &data.topology.profiles_lfps, &manifest, routes).unwrap();
    let positions: Vec<_> = good["sumo:route-0"]
        .handoffs()
        .iter()
        .map(|w| w.source_index)
        .collect();
    assert_eq!(positions, [2, 3]);
    let single = convert(NET, DUE).unwrap();
    assert!(
        read_route_catalog(
            &checked_revision(&single.topology.network_lfca).unwrap(),
            &data.topology.profiles_lfps,
            &manifest,
            routes
        )
        .is_err()
    );
    let original: toml::Table = toml::from_slice(routes).unwrap();
    let mutated = |doc: &toml::Table| {
        let bytes = toml::to_string(doc).unwrap().into_bytes();
        assert!(
            read_route_catalog(&revision, &data.topology.profiles_lfps, &manifest, &bytes).is_err()
        );
        let mut paired: toml::Table = toml::from_slice(&manifest).unwrap();
        paired["files"]["routes.toml"]["bytes"] = toml::Value::Integer(bytes.len() as i64);
        paired["files"]["routes.toml"]["sha256"] = toml::Value::String(sha256_digest(&bytes));
        read_route_catalog(
            &revision,
            &data.topology.profiles_lfps,
            toml::to_string(&paired).unwrap().as_bytes(),
            &bytes,
        )
    };
    let mut shifted = original.clone();
    shifted["profile_set_id"] = toml::Value::String("0".repeat(64));
    assert_eq!(
        mutated(&shifted).unwrap_err().check_fault(),
        Some((CheckFault::RouteCatalogInvalid, vec![]))
    );
    let range = |a, b| toml::Value::Array(vec![toml::Value::Integer(a), toml::Value::Integer(b)]);
    let mut doc = original.clone();
    doc["routes"][0]["handoffs"][0]["stations_mm"] = range(45_000, 50_000);
    doc["routes"][0]["handoffs"][1]["stations_mm"] = range(20_000, 30_000);
    assert!(mutated(&doc).is_err());
    doc["routes"][0]["handoffs"][1]["stations_mm"] = range(48_000, 60_000);
    assert!(mutated(&doc).is_ok());
    for (field, value) in [
        ("owner", toml::Value::String("00".repeat(16))),
        ("source_index", toml::Value::Integer(3)),
        ("stations_mm", range(0, 120_000)),
    ] {
        let mut doc = original.clone();
        doc["routes"][0]["handoffs"][0][field] = value;
        assert!(mutated(&doc).is_err());
    }
    let mut doc = original.clone();
    doc["routes"][0]["edge_ids"]
        .as_array_mut()
        .unwrap()
        .remove(1);
    assert!(mutated(&doc).is_err(), "incomplete first maneuver");
    let mut doc = original.clone();
    doc["records"][0]["population_rank"] = toml::Value::Integer(1);
    assert!(mutated(&doc).is_err());
    let mut doc = original.clone();
    doc["selection"]["route_catalog_count"] = toml::Value::Integer(2);
    assert!(mutated(&doc).is_err());
    for (field, value) in [
        ("position_mm", toml::Value::Integer(1_112)),
        ("reference_length_mm", toml::Value::Integer(200)),
        ("lane_id", "B_1".into()),
        ("reference_lane_id", ":J1_0_0".into()),
    ] {
        let mut doc = original.clone();
        doc["records"][0]["arrival"][field] = value;
        let error = mutated(&doc).unwrap_err();
        let (code, subjects) = error.rejection();
        assert_eq!(code, crate::RejectionCode::ConverterInvariant);
        assert_eq!(subjects, ["commuter", "sumo:route-0"], "{field}: {error}");
    }
    // 旧取样规则的目录同样拒绝。
    for derivation in ["unknown", "LF-REAL-LUST-ARRIVAL-v1"] {
        let mut doc = original.clone();
        doc["selection"]["arrival_derivation_id"] = derivation.into();
        let error = mutated(&doc).unwrap_err();
        assert!(error.to_string().contains(derivation), "{error}");
    }
    // 相同边序列可持有不同登记窗口。读回保留各自的人口引用。
    let mut doc = original.clone();
    let mut second_route = doc["routes"][0].clone();
    second_route["id"] = "sumo:route-1".into();
    second_route["handoffs"][0]["stations_mm"] = range(20_000, 30_000);
    doc["routes"].as_array_mut().unwrap().push(second_route);
    let mut second_record = doc["records"][0].clone();
    second_record["population_rank"] = 1.into();
    second_record["vehicle_id"] = "same-16".into();
    second_record["source_vehicle_ordinal"] = 1.into();
    second_record["route_id"] = "sumo:route-1".into();
    doc["records"].as_array_mut().unwrap().push(second_record);
    doc["selection"]["selected_count"] = 2.into();
    doc["selection"]["route_catalog_count"] = 2.into();
    let bytes = toml::to_string(&doc).unwrap();
    let mut paired: toml::Table = toml::from_slice(&manifest).unwrap();
    paired["counts"]["routes"] = 2.into();
    paired["counts"]["population_records"] = 2.into();
    paired["files"]["routes.toml"]["bytes"] = (bytes.len() as i64).into();
    paired["files"]["routes.toml"]["sha256"] = sha256_digest(bytes.as_bytes()).into();
    let inputs = read_route_catalog(
        &revision,
        &data.topology.profiles_lfps,
        toml::to_string(&paired).unwrap().as_bytes(),
        bytes.as_bytes(),
    )
    .unwrap();
    assert_ne!(
        inputs["sumo:route-0"].handoffs()[0].stations_mm,
        inputs["sumo:route-1"].handoffs()[0].stations_mm
    );
    let mut doc = original;
    for version in ["0.1", "0.2", "0.3"] {
        doc["format_version"] = version.into();
        assert!(mutated(&doc).is_err(), "accepted version {version}");
    }
}

fn historical_profiles() -> std::sync::Arc<laneflow_static_network::CheckedParticipantProfileSet> {
    crate::output::emit::test_profiles(
        &crate::output::emit::compile_profiles(
            VehicleProfiles::explicit_xml(VTYPES).unwrap().rows(),
        )
        .unwrap(),
    )
}
