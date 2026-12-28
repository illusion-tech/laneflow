use super::{JUNCTION, SIGNALS};
use crate::{
    CheckFault,
    convert::{
        executable_demand::{
            DUE, build_manifest_toml, convert_with_options, convert_with_signals, install_world,
        },
        routes::compiled::{checked_revision, edge_ordinal},
        topology::TopologyConvertOptions,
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
fn an_arrival_beside_a_corner_preserves_the_controlled_lane_and_the_upstream_handoff() {
    use crate::convert::routes::compiled::passenger_class;

    // C_0 在中点有 2° 的折点。23,937 mm 的到达点远离折点；15,655 mm 的到达点落在倒圆圆弧的
    // 折点旁，发射时设为折点。两种情形都没有恢复记录，受控车道和上游换道窗口相同。
    // A 只接 B_0，只有 B_1 能进入 C。一辆车在 C 内结束，另一辆越过 C 末端的停止线，进入 D。
    let net = include_str!("../../../../tests/fixtures/minimal/arrival-corner.net.xml");
    let signals = r#"<additional><tlLogic id="J3" type="static" programID="1" offset="0"><phase duration="30" state="G"/><phase duration="30" state="r"/></tlLogic></additional>"#;
    let mut windows = Vec::new();
    for (id, station) in [("corner-0", 23_937), ("corner-176", 15_655)] {
        let due = demand(&[(id, "A B C"), ("through", "A B C D")]);
        let data = convert_with_options(
            net,
            signals,
            &due,
            &TopologyConvertOptions {
                direction_profile: laneflow_compiler::GeometryDirectionProfile::Compact5Deg,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(data.topology.geometry_recovery.is_empty());
        let revision = checked_revision(&data.topology.network_lfca).unwrap();
        let routes = read_route_catalog(
            &revision,
            &data.topology.profiles_lfps,
            &build_manifest_toml(&data, false).unwrap(),
            data.routes_toml.as_ref().unwrap(),
        )
        .unwrap();
        let cut = edge_ordinal(&revision, &format!("sumo:arrival.435f30.{station}")).unwrap();
        let [tail, crossing, left, right] = ["sumo:C_0", "sumo::J3_0_0", "sumo:B_0", "sumo:B_1"]
            .map(|key| edge_ordinal(&revision, key).unwrap());
        let relations = revision.traffic().relations();
        assert!(relations.stop_line_for_edge(cut).is_none());
        let stop = relations.stop_line_for_edge(tail).unwrap();
        let [gate] = relations.stop_line(stop).unwrap().gates() else {
            panic!("one controlled maneuver")
        };
        let gate = relations.maneuver_gate(*gate).unwrap();
        assert_eq!(gate.stop_line(), stop);
        assert!(gate.signal_group().is_some());

        assert_eq!(routes.len(), 2);
        assert!(routes.values().any(|r| r.edges().last() == Some(&cut)));
        assert!(
            routes
                .values()
                .any(|r| r.edges().windows(3).any(|w| w == [cut, tail, crossing]))
        );
        let class = passenger_class(&revision).unwrap();
        let denied = edge_ordinal(&revision, "sumo:pedestrian_0").unwrap();
        assert!(matches!(
            revision.handoff_targets(denied, Some(class)),
            Err(laneflow_static_network::vehicle::HandoffTargetsError::SourceDenied)
        ));
        let target = revision
            .handoff_targets(left, Some(class))
            .unwrap()
            .find(|t| t.edges() == [left, right])
            .unwrap();
        let permitted: Vec<_> = target.allowed_stations_mm().collect();
        assert!(!permitted.is_empty());
        for route in routes.values() {
            let [handoff] = route.handoffs() else {
                panic!("B_0 to B_1 is required")
            };
            assert_eq!(handoff.source_index, 2);
            assert!(permitted.contains(&handoff.stations_mm));
            revision
                .bind_route_handoff_window(
                    revision.network_revision(),
                    target.window(handoff.stations_mm),
                )
                .unwrap();
        }
        windows.push(permitted);
    }
    assert_eq!(windows[0], windows[1]);
}

#[test]
fn originally_failed_external_lane_preserves_a_stop_and_a_required_handoff() {
    let net = include_str!("../../../../tests/fixtures/minimal/external-recovery.net.xml");
    let signals = r#"<additional><tlLogic id="J3" type="static" programID="1" offset="0"><phase duration="30" state="G"/><phase duration="30" state="r"/></tlLogic></additional>"#;
    let due = demand(&[("recovered-45", "A B C"), ("through", "A B C D")]);
    let (result, source) = observe::capture_source(|| convert_with_signals(net, signals, &due));
    let data = result.unwrap();
    assert_eq!(
        data.topology
            .geometry_recovery
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        ["sumo:C_0"]
    );
    let revision = checked_revision(&data.topology.network_lfca).unwrap();
    let cut = edge_ordinal(&revision, "sumo:arrival.435f30.18325").unwrap();
    let tail = edge_ordinal(&revision, "sumo:C_0").unwrap();
    assert_eq!(revision.traffic().successors(cut), Some(&[tail][..]));
    let relations = revision.traffic().relations();
    assert!(relations.stop_line_for_edge(cut).is_none());
    assert!(relations.stop_line_for_edge(tail).is_some());
    let routes = read_route_catalog(
        &revision,
        &data.topology.profiles_lfps,
        &build_manifest_toml(&data, false).unwrap(),
        data.routes_toml.as_ref().unwrap(),
    )
    .unwrap();
    assert_eq!(routes.len(), 2);
    assert!(routes.values().any(|r| r.edges().last() == Some(&cut)));
    assert!(
        routes
            .values()
            .any(|r| r.edges().windows(2).any(|w| w == [cut, tail]))
    );
    assert!(routes.values().all(|r| r.handoffs().len() == 1));
    super::assert_registration(&data, &source, "sumo:C_0");
    let denied = net.replace(r#"<lane id="B_0""#, r#"<lane id="B_0" changeLeft="bus""#);
    let error = convert_with_signals(&denied, signals, &due).unwrap_err();
    assert_eq!(
        error.check_fault().map(|(fault, _)| fault),
        Some(crate::CheckFault::RoadTransitionForbidden),
        "{error}"
    );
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
        &data.topology.profiles_lfps,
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
    let routes =
        read_route_catalog(&revision, &data.topology.profiles_lfps, &manifest, bytes).unwrap();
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
        "arrival.776573745f30.15454",
        "arrival.776573745f30.16868",
        "arrival.776573745f30.18686",
        "west_0",
        ":J_1_0",
        "arrival.736f7574685f30.17272",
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
    let profile = crate::output::emit::test_profiles(&data.topology.profiles_lfps)
        .ordinal(VehicleProfileId::from_untyped(stable))
        .expect("passenger profile");
    // 最后一例在原车道 16 m 处摆放 5 m 车身，前杠在第 2 段，车尾仍在第 1 段。
    for (vehicle_id, count, last_progress, start_index, start_progress) in [
        ("车辆-1", 1, 15_454, 0, 0),
        ("veh_000001", 2, 16_868 - 15_454, 0, 0),
        ("1", 3, 18_686 - 16_868, 0, 0),
        ("through", 6, 17_272, 0, 0),
        ("through", 6, 17_272, 1, 16_000 - 15_454),
    ] {
        let mut world = install_world(
            &revision,
            crate::output::emit::test_profiles(&data.topology.profiles_lfps),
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
                Some((35_000 / STEP_MS - 1, 20_000 - 18_686)),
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
    let error = convert_with_signals(&net, SIGNALS, &due).unwrap_err();
    assert_eq!(
        error.check_fault(),
        Some((CheckFault::ArrivalCutsIncompatible, vec!["sumo:west_0"])),
        "{error}"
    );
    // 说明文字给出车道、两个切点和两辆车。
    for detail in ["west_0", "18755", "18958", "near-38", "near-12"] {
        assert!(error.to_string().contains(detail), "{error}");
    }
}

#[test]
fn a_cut_that_cannot_become_a_knot_reports_its_vehicle() {
    use crate::convert::arrival::{arrival_key, station_mm};
    // east_0 的末弦长 0.25 m，与其前的直线成 1°。19,696 mm 的到达点在折点前 54 mm。
    // 把它设为折点要移去末弦的内侧端点，末弦方向会改变约 0.17°，超出 0.1° 的上限，
    // 于是按原折点送编，切点留下 54 mm 的短弦。
    let net = JUNCTION.replace(
        "6816.88,5727.52 6836.88,5727.52",
        "6816.88,5727.52 6836.63,5727.52 6836.88,5727.5156",
    );
    let vehicle = (0..10_000)
        .map(|i| format!("near-end-{i}"))
        .find(|id| station_mm(arrival_key(id), 20_000) == Some(19_696))
        .unwrap();
    let due = demand(&[(&vehicle, "east")]);
    let error = convert_with_signals(&net, SIGNALS, &due).unwrap_err();
    assert!(
        error
            .violations()
            .contains(&crate::error::Violation::DegenerateSegment),
        "{error}"
    );
    // 说明文字给出车道、切点和车辆。
    for detail in ["east_0", "19696", &vehicle] {
        assert!(error.to_string().contains(detail), "{error}");
    }
}

#[test]
fn a_repeated_road_traverses_its_cut_before_returning_to_finish() {
    let semicircle = |start: i32| {
        (start..=start + 180)
            .map(|degree| {
                let angle = f64::from(degree).to_radians();
                let x = 6800.0 + 100.0 * libm::cos(angle);
                let y = 5700.0 + 100.0 * libm::sin(angle);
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
        &data.topology.profiles_lfps,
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
    install_world(
        &revision,
        crate::output::emit::test_profiles(&data.topology.profiles_lfps),
        WorldPolicySelection::NotRequired,
        16,
    )
    .register_route(input.clone())
    .unwrap();
}
