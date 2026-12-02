use super::{JUNCTION, SIGNALS};
use crate::{
    convert::{
        executable_demand::{DUE, build_manifest_toml, convert_with_signals, install_world},
        routes::compiled::{checked_revision, edge_ordinal},
    },
    output::emit::{LUST_NAMESPACE, observe, registration_fixture},
    read_route_catalog,
};
use laneflow_compiler::derive_canonical_stable_id_v1;
use laneflow_runtime::{
    PolicyPin, RouteError, RouteRegisterInput, TickInput, VehicleSpawnInput, VehicleStatus,
    WorldPolicySelection,
};
use laneflow_static_contract::{EntityKind, VehicleProfileId};

const STEP_MS: u64 = 8;

fn demand(trips: &[(&str, &str)]) -> String {
    let mut xml = String::from("<routes>");
    for (id, roads) in trips {
        let row = DUE
            .strip_prefix("<routes>")
            .unwrap()
            .strip_suffix("</routes>")
            .unwrap();
        xml.push_str(&row.replace("commuter", id).replace("A B C", roads));
    }
    xml.push_str("</routes>");
    xml
}

#[test]
fn interior_destinations_and_through_traffic_share_the_controlled_lane() {
    let due = demand(&[
        ("车辆-1", "west"),
        ("veh_000001", "west"),
        ("1", "west"),
        ("through", "west south"),
    ]);
    let (converted, source) =
        observe::capture_source(|| convert_with_signals(JUNCTION, SIGNALS, &due));
    let mut data = converted.expect("production arrival cuts");
    let emitted = checked_revision(&data.topology.network_lfca).unwrap();
    let direct = read_route_catalog(
        &emitted,
        &build_manifest_toml(&data, false).unwrap(),
        data.routes_toml.as_ref().unwrap(),
    )
    .expect("catalog paired with the original production LFCA");
    assert_eq!(direct.len(), 4);
    let (lfca, policy) = registration_fixture::with_signal_policy(&source).expect("host policy");
    data.topology.network_lfca = lfca;
    let revision = checked_revision(&data.topology.network_lfca)
        .expect("checked LFCA with all terminal edges");
    let manifest = build_manifest_toml(&data, false).unwrap();
    let bytes = data.routes_toml.as_ref().unwrap();
    let routes = read_route_catalog(&revision, &manifest, bytes).unwrap();
    let table: toml::Table = toml::from_slice(bytes).unwrap();
    let route_for = |vehicle: &str| {
        let row = table["records"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["vehicle_id"].as_str() == Some(vehicle))
            .unwrap();
        &routes[row["route_id"].as_str().unwrap()]
    };
    let edges = [
        "arrival.776573745f30.2323",
        "arrival.776573745f30.7777",
        "arrival.776573745f30.15050",
        "west_0",
        ":J_1_0",
        "arrival.736f7574685f30.9595",
    ]
    .map(|id| edge_ordinal(&revision, &format!("sumo:{id}")).expect("fixture lane"));
    let relations = revision.traffic().relations();
    assert!(
        edges[..3]
            .iter()
            .all(|e| relations.stop_line_for_edge(*e).is_none()),
        "interior cuts"
    );
    assert!(
        relations.stop_line_for_edge(edges[3]).is_some(),
        "original stop line"
    );
    let stable =
        derive_canonical_stable_id_v1(EntityKind::VehicleProfile, LUST_NAMESPACE, "passenger1")
            .expect("passenger profile key");
    let profile = revision
        .identity()
        .ordinal(VehicleProfileId::from_untyped(stable))
        .expect("passenger profile");
    // 最后一例在原车道 6 m 处摆放 5 m 车身，前杠在第 2 段，车尾仍在第 1 段。
    for (vehicle_id, count, last_progress, start_index, start_progress) in [
        ("车辆-1", 1, 2_323, 0, 0),
        ("veh_000001", 2, 7_777 - 2_323, 0, 0),
        ("1", 3, 15_050 - 7_777, 0, 0),
        ("through", 6, 9_595, 0, 0),
        ("through", 6, 9_595, 1, 6_000 - 2_323),
    ] {
        let mut world = install_world(
            &revision,
            WorldPolicySelection::Pinned(PolicyPin { policy }),
            STEP_MS,
        );
        assert_eq!(
            world.register_route(RouteRegisterInput::new(edges[..4].to_vec())),
            Err(RouteError::ManeuverMismatch),
            "the unsatisfied stop line still rejects a terminal route"
        );
        let input = route_for(vehicle_id);
        assert_eq!(input.edges(), &edges[..count]);
        let route = world
            .register_route(input.clone())
            .expect("registered full route");
        let spawn = VehicleSpawnInput::new(profile, route, start_index, start_progress, 0);
        let spawn = if start_index == 0 {
            spawn.with_open_entrance()
        } else {
            spawn
        };
        let vehicle = world
            .spawn_vehicle(spawn)
            .expect("place vehicle on original west lane");
        let mut last_red_stop = None;
        let mut passed_internal = false;
        // 南向在原程序前 35 s 为红，随后 31 s 为绿。
        for _ in 0..8_250 {
            world.step(TickInput::new(STEP_MS)).expect("regular tick");
            let state = world.vehicle(vehicle).expect("committed vehicle");
            if count == edges.len() && world.tick_index() * STEP_MS < 35_000 {
                assert!(
                    state.route_edge_index() <= 3,
                    "crossed south on red at tick {}",
                    world.tick_index()
                );
                if state.route_edge_index() == 3 && state.speed_mm_s() == 0 {
                    last_red_stop = Some((world.tick_index(), state.progress_mm()));
                }
            }
            passed_internal |= state.route_edge_index() == 4;
            if state.status() == VehicleStatus::Completed {
                break;
            }
        }
        let end = world.vehicle(vehicle).expect("final vehicle");
        assert_eq!(
            end.status(),
            VehicleStatus::Completed,
            "{count} route edges"
        );
        assert_eq!(
            end.route_edge_index(),
            u32::try_from(count - 1).expect("fixture cursor"),
            "completion cursor"
        );
        assert_eq!(
            end.progress_mm(),
            last_progress,
            "front bumper at the edge end"
        );
        if count == edges.len() {
            assert_eq!(
                last_red_stop,
                Some((35_000 / STEP_MS - 1, 20_000 - 15_050)),
                "front bumper held at the original stop line on the last red tick"
            );
            assert!(passed_internal, "traversed the original south maneuver");
        } else {
            assert!(
                world.tick_index() * STEP_MS < 35_000,
                "interior destination during red"
            );
        }
    }
}

#[test]
fn an_unrepresentable_pair_of_cuts_rejects_the_fixture_delivery() {
    let net = JUNCTION.replace(
        "length=\"20.00\" shape=\"6786.88",
        "length=\"44.00\" shape=\"6786.88",
    );
    let due = demand(&[("near-38", "west"), ("near-12", "west")]);
    let error = convert_with_signals(&net, SIGNALS, &due)
        .unwrap_err()
        .to_string();
    for detail in ["west_0", "5778", "5981", "near-38", "near-12"] {
        assert!(error.contains(detail), "{error}");
    }
}

#[test]
fn a_cut_too_close_to_a_source_vertex_reports_its_vehicle() {
    let net = JUNCTION.replace(
        "6786.88,5727.52 6806.88,5727.52",
        "6786.88,5727.52 6794.68,5727.53 6806.88,5727.52",
    );
    let due = demand(&[("veh_000001", "west")]);
    let error = convert_with_signals(&net, SIGNALS, &due)
        .unwrap_err()
        .to_string();
    for detail in ["DegenerateSegment", "west_0", "7777", "veh_000001"] {
        assert!(error.contains(detail), "{error}");
    }
}

#[test]
fn a_repeated_road_traverses_its_cut_before_returning_to_finish() {
    let semicircle = |start: i32| {
        (start..=start + 180)
            .map(|degree| {
                let angle = f64::from(degree).to_radians();
                let x = 6800.0 + 100.0 * angle.cos();
                let y = 5700.0 + 100.0 * angle.sin();
                format!("{x:.6},{y:.6}")
            })
            .collect::<Vec<_>>()
            .join(" ")
    };
    let outward = semicircle(0);
    let back = semicircle(180);
    let net = format!(
        r#"<net>
        <location netOffset="-285448.66,-5492398.13" convBoundary="0,0,13613.76,11455.04"/>
        <edge id="ring" from="J" to="K"><lane id="ring_0" index="0" speed="3" length="314.155" shape="{outward}"/></edge>
        <edge id="back" from="K" to="J"><lane id="back_0" index="0" speed="3" length="314.155" shape="{back}"/></edge>
        <junction id="J" type="priority" incLanes="back_0" intLanes=""/>
        <junction id="K" type="priority" incLanes="ring_0" intLanes=""/>
        <connection from="ring" to="back" fromLane="0" toLane="0"/>
        <connection from="back" to="ring" fromLane="0" toLane="0"/>
    </net>"#
    );
    let data = convert_with_signals(
        &net,
        "<additional/>",
        &demand(&[("commuter", "ring back ring")]),
    )
    .unwrap();
    let revision = checked_revision(&data.topology.network_lfca).unwrap();
    let inputs = read_route_catalog(
        &revision,
        &build_manifest_toml(&data, false).unwrap(),
        data.routes_toml.as_ref().unwrap(),
    )
    .unwrap();
    let input = &inputs["sumo:route-0"];
    let edges = input.edges();
    assert_eq!(edges.len(), 4);
    assert_eq!(edges[0], edges[3]);
    assert_eq!(Some(edges[1]), edge_ordinal(&revision, "sumo:ring_0"));
    assert_eq!(Some(edges[2]), edge_ordinal(&revision, "sumo:back_0"));
    assert_ne!(edges[0], edges[1]);
    install_world(&revision, WorldPolicySelection::NotRequired, 16)
        .register_route(input.clone())
        .unwrap();
}
