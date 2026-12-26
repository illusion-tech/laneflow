//! #1903：绑定路线时拒绝冲突门下游空净空不足以让整车清空冲突区的车辆。

use std::sync::Arc;

use super::*;
use laneflow_runtime::{
    ConflictDownstreamClearanceError, DownstreamClearanceLimit, deterministic_state_digest,
};
use laneflow_static_contract::VehicleProfileId;

const CONFLICT_NS: &str = "city/runtime-conflict";

fn default_config() -> WorldConfig {
    WorldConfig::try_new(WorldConfigInput {
        vehicle_capacity: 8,
        route_capacity: 8,
        route_edge_occurrence_capacity: 128,
        route_conflict_occurrence_capacity: 16,
        fixed_delta_time_ms: 100,
    })
    .expect("有效的交通配置")
}

fn world_digest(world: &TrafficWorld) -> laneflow_runtime::StateDigest {
    let snapshot = world.capture_snapshot().expect("capture snapshot");
    deterministic_state_digest(&snapshot).expect("digest")
}

fn register_conflict_edges(world: &mut TrafficWorld, keys: &[&str]) -> RouteHandle {
    let edges: Vec<_> = keys
        .iter()
        .map(|key| {
            let stable =
                derive_canonical_stable_id_v1(EntityKind::LaneEdge, CONFLICT_NS, key).expect("id");
            world
                .revision()
                .identity()
                .ordinal(LaneEdgeId::from_untyped(stable))
                .expect(key)
        })
        .collect();
    world
        .register_route(RouteRegisterInput::new(edges))
        .expect("register conflict route")
}

fn revision_with_clearance(
    internal_m: f64,
    next_gate: bool,
    clearance: (u32, f64),
    short_vehicle: bool,
    loop_east: bool,
) -> Arc<SharedNetworkRevision> {
    compile_road_editing_revision(conflict_road_editing_module_with_shape_and_speed(
        2,
        false,
        true,
        false,
        13.0,
        ConflictPolicyFixture {
            next_gate,
            short_vehicle,
            loop_east,
            close_internal_m: internal_m,
            clearance: Some(clearance),
            ..ConflictPolicyFixture::default()
        },
    ))
}

#[test]
fn counterexample_two_consecutive_gates_rejected_at_spawn_with_details() {
    let revision = late_waiting_revision(true);
    let mut world = install_fixture(Arc::clone(&revision), default_config()).expect("world");
    let routes = yield_routes(&mut world, revision.as_ref());
    let north = routes[1];
    let north_edges = world.route_edges(north).expect("north route").to_vec();
    let lengths = world.traffic().lane_lengths_millimetres();
    assert_eq!(
        north_edges
            .iter()
            .map(|edge| lengths[edge.index()])
            .collect::<Vec<_>>(),
        vec![13_000, 13_000, 5_000, 1_000],
        "fixture route lengths match the reported 13/13/5/1 m counterexample"
    );
    let first_gate = world.route_gate(north, 0).expect("first gate").gate();
    let next_gate = world.route_gate(north, 1).expect("next gate").gate();
    let cursor = world.command_cursor();
    let sequence = world.observation_state_sequence();
    let result = world.spawn_vehicle(
        VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), north, 0, 13_000, 0)
            .with_open_entrance(),
    );
    assert_eq!(
        result,
        Err(SpawnError::ConflictDownstreamClearance(
            ConflictDownstreamClearanceError {
                gate_hop: 0,
                gate: first_gate,
                limit: DownstreamClearanceLimit::NextGate {
                    hop: 1,
                    gate: next_gate,
                },
                deficit_mm: 2_500,
            }
        ))
    );
    assert!(world.live_vehicles().is_empty());
    assert_eq!(world.command_cursor(), cursor);
    assert_eq!(world.observation_state_sequence(), sequence);
}

#[test]
fn boundary_exact_minus_one_and_plus_one_mm_for_next_gate_and_route_end() {
    // NextGate 边界：内部边长 13 m，车长 4.5 m。清空点在 8.500 m（恰够）、8.501 m（差 1 mm）、8.499 m（多 1 mm）。
    for (clearance_m, expected_deficit) in [(8.500, None), (8.501, Some(1)), (8.499, None)] {
        let revision = revision_with_clearance(13.0, true, (1, clearance_m), false, false);
        let mut world = install_fixture(Arc::clone(&revision), default_config()).expect("world");
        let routes = yield_routes(&mut world, revision.as_ref());
        let route = routes[0];
        let gate0 = world.route_gate(route, 0).expect("gate 0").gate();
        let gate1 = world.route_gate(route, 1).expect("gate 1").gate();
        let spawned = world.spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 10_000, 0)
                .with_open_entrance(),
        );
        match expected_deficit {
            Some(deficit_mm) => {
                assert_eq!(
                    spawned,
                    Err(SpawnError::ConflictDownstreamClearance(
                        ConflictDownstreamClearanceError {
                            gate_hop: 0,
                            gate: gate0,
                            limit: DownstreamClearanceLimit::NextGate {
                                hop: 1,
                                gate: gate1,
                            },
                            deficit_mm,
                        }
                    ))
                );
                assert!(world.live_vehicles().is_empty());
            }
            None => {
                let handle = spawned.expect("next-gate boundary admits valid vehicle");
                let mut acquired = false;
                for _ in 0..400 {
                    world.step(TickInput::new(100)).expect("step");
                    acquired |= world.conflict_reservation(handle).is_some();
                    if world
                        .vehicle(handle)
                        .is_some_and(|state| state.status() == VehicleStatus::Completed)
                    {
                        break;
                    }
                }
                assert!(acquired, "valid vehicle acquires reservation");
                assert_eq!(
                    world.vehicle(handle).expect("vehicle").status(),
                    VehicleStatus::Completed
                );
            }
        }
    }

    // RouteEnd 边界：出口边长 13 m，车长 4.5 m。清空点在出口边 8.500 m（恰够）、8.501 m（差 1 mm）、8.499 m（多 1 mm）。
    for (clearance_m, expected_deficit) in [(8.500, None), (8.501, Some(1)), (8.499, None)] {
        let revision = revision_with_clearance(13.0, false, (2, clearance_m), false, false);
        let mut world = install_fixture(Arc::clone(&revision), default_config()).expect("world");
        let routes = yield_routes(&mut world, revision.as_ref());
        let route = routes[0];
        let gate0 = world.route_gate(route, 0).expect("gate 0").gate();
        let spawned = world.spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 10_000, 0)
                .with_open_entrance(),
        );
        match expected_deficit {
            Some(deficit_mm) => {
                assert_eq!(
                    spawned,
                    Err(SpawnError::ConflictDownstreamClearance(
                        ConflictDownstreamClearanceError {
                            gate_hop: 0,
                            gate: gate0,
                            limit: DownstreamClearanceLimit::RouteEnd,
                            deficit_mm,
                        }
                    ))
                );
                assert!(world.live_vehicles().is_empty());
            }
            None => {
                let handle = spawned.expect("route-end boundary admits valid vehicle");
                let mut acquired = false;
                for _ in 0..400 {
                    world.step(TickInput::new(100)).expect("step");
                    acquired |= world.conflict_reservation(handle).is_some();
                    if world
                        .vehicle(handle)
                        .is_some_and(|state| state.status() == VehicleStatus::Completed)
                    {
                        break;
                    }
                }
                assert!(acquired, "valid vehicle acquires reservation");
                assert_eq!(
                    world.vehicle(handle).expect("vehicle").status(),
                    VehicleStatus::Completed
                );
            }
        }
    }
}

#[test]
fn exact_clearance_preserves_each_gate_reservation_and_next_tick_after_restore() {
    // 第一处净空恰好够整车通过。每一拍都从当前快照冷恢复，将下一拍与连续执行对照。
    let revision = revision_with_clearance(13.0, true, (1, 8.5), false, false);
    let mut world = install_fixture(Arc::clone(&revision), default_config()).expect("world");
    let route = register_conflict_edges(&mut world, &["east-entry", "east-internal", "west-exit"]);
    let vehicle = world
        .spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 10_000, 0)
                .with_open_entrance(),
        )
        .expect("exact clearance");
    // 内部 claim_serial 不入档。分别核对各自世界内的持有者，再比较预约语义。
    let reservation = |world: &TrafficWorld, handle| {
        world.conflict_reservation(handle).map(|held| {
            assert_eq!(held.owner(), handle);
            assert_eq!(held.downstream_owner(), handle);
            assert_eq!(held.route(), world.vehicle(handle).unwrap().route());
            (
                held.admission_gate_hop(),
                held.maneuver_occurrence_index(),
                held.passage_range().first_conflict_occurrence_index(),
                held.passage_range().passage_count(),
                held.downstream_claim_count(),
                held.acquired_tick(),
            )
        })
    };
    let mut acquired = [false; 2];
    for tick in 0..400 {
        let mut restored = restore_lfrs(
            &encode_lfrs(&world.capture_snapshot().unwrap()),
            Arc::clone(&revision),
            world.committed_source().clone(),
            world.config(),
            world.execution_config(),
            SnapshotRestoreLimits::new(1_048_576, 1_024),
        )
        .expect("restore legal vehicle")
        .into_world();
        let restored_vehicle = restored.live_vehicles()[0];
        assert_eq!(world_digest(&world), world_digest(&restored), "tick {tick}");
        let held = reservation(&world, vehicle);
        assert_eq!(
            held,
            reservation(&restored, restored_vehicle),
            "tick {tick}"
        );
        if let Some((hop, ..)) = held {
            acquired[hop as usize] = true;
        }
        if world.vehicle(vehicle).unwrap().status() == VehicleStatus::Completed {
            assert_eq!(acquired, [true, true]);
            assert!(held.is_none());
            return;
        }
        world.step(TickInput::new(100)).expect("step");
        restored.step(TickInput::new(100)).expect("restored step");
        assert_eq!(
            world.latest_conflict_decisions(),
            restored.latest_conflict_decisions(),
            "decisions after tick {tick}",
        );
        assert_eq!(
            world_digest(&world),
            world_digest(&restored),
            "after tick {tick}"
        );
    }
    panic!("vehicle did not complete both gates");
}

#[test]
fn repeated_gate_on_loop_and_already_passed_gate() {
    // 环路重复经过同一道门：在两圈路线上，第 1 圈的 hop=0 已经由车尾清空，
    // 第 2 圈再次经过同一物理门（hop=3）时，距下一道门仅剩 4_499 mm（差 1 mm）必须拒绝。
    let short_loop =
        compile_road_editing_revision(conflict_road_editing_module_with_shape_and_speed(
            2,
            false,
            true,
            false,
            13.0,
            ConflictPolicyFixture {
                loop_east: true,
                next_gate: true,
                clearance: Some((1, 8.501)),
                ..ConflictPolicyFixture::default()
            },
        ));
    let mut short_world =
        install_fixture(Arc::clone(&short_loop), default_config()).expect("short loop world");
    let two_laps = register_conflict_edges(
        &mut short_world,
        &[
            "east-entry",
            "east-internal",
            "west-exit",
            "east-entry",
            "east-internal",
            "west-exit",
        ],
    );
    let first_gate = short_world
        .route_gate(two_laps, 0)
        .expect("first pass gate")
        .gate();
    let second_gate = short_world
        .route_gate(two_laps, 3)
        .expect("second pass gate")
        .gate();
    let second_next_gate = short_world
        .route_gate(two_laps, 4)
        .expect("second pass next gate")
        .gate();
    assert_eq!(first_gate, second_gate, "same physical gate visited twice");
    // 放在第 1 圈 west-exit 10 m（车尾在 5.5 m，已完全清空 hop=0 和 hop=1），
    // 只剩第 2 圈的 hop=3（同一物理门），应精确报错 hop=3、NextGate(hop=4)、差 1 mm。
    assert_eq!(
        short_world.spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), two_laps, 2, 10_000, 0,)
                .with_open_entrance()
        ),
        Err(SpawnError::ConflictDownstreamClearance(
            ConflictDownstreamClearanceError {
                gate_hop: 3,
                gate: second_gate,
                limit: DownstreamClearanceLimit::NextGate {
                    hop: 4,
                    gate: second_next_gate,
                },
                deficit_mm: 1,
            }
        )),
        "second pass through the same physical gate must be checked"
    );

    // 已通过的门：在两道门无等待区（resource_free_release）夹具上，hop=0 下游距 hop=1 仅剩 2 m（不足 4.5 m），
    // 但车辆放在 (2, 4_500) 处车尾已在 (2, 0) > (1, 11_000)，已完全通过 hop=0，允许正常绑定并完成。
    let passed_rev =
        compile_road_editing_revision(conflict_road_editing_module_with_shape_and_speed(
            2,
            false,
            true,
            false,
            13.0,
            ConflictPolicyFixture {
                resource_free_release: true,
                clearance: Some((1, 11.0)),
                ..ConflictPolicyFixture::default()
            },
        ));
    let mut passed_world =
        install_fixture(Arc::clone(&passed_rev), default_config()).expect("passed world");
    let routes = yield_routes(&mut passed_world, passed_rev.as_ref());
    let east = routes[0];
    // 先确认未通过 hop=0 时确实因 NextGate 差 2_500 mm 被拒绝。
    let passed_gate0 = passed_world.route_gate(east, 0).expect("gate 0").gate();
    let passed_gate1 = passed_world.route_gate(east, 1).expect("gate 1").gate();
    assert_eq!(
        passed_world.spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), east, 0, 10_000, 0)
                .with_open_entrance()
        ),
        Err(SpawnError::ConflictDownstreamClearance(
            ConflictDownstreamClearanceError {
                gate_hop: 0,
                gate: passed_gate0,
                limit: DownstreamClearanceLimit::NextGate {
                    hop: 1,
                    gate: passed_gate1,
                },
                deficit_mm: 2_500,
            }
        ))
    );
    // 车头在 (2, 4_500)，车尾在 (2, 0) > (1, 11_000)，已清空 hop=0；hop=1 无冲突通行段。
    let vehicle = passed_world
        .spawn_vehicle(VehicleSpawnInput::new(
            VehicleProfileOrdinal::from_raw(0),
            east,
            2,
            4_500,
            0,
        ))
        .expect("already passed conflict gate must not reject spawn");
    for _ in 0..200 {
        passed_world.step(TickInput::new(100)).expect("step");
        if passed_world
            .vehicle(vehicle)
            .is_some_and(|state| state.status() == VehicleStatus::Completed)
        {
            break;
        }
    }
    assert_eq!(
        passed_world.vehicle(vehicle).expect("vehicle").status(),
        VehicleStatus::Completed
    );
}

#[test]
fn temporary_queue_waits_and_completes_after_downstream_clears() {
    // 合法空下游（内部边 13 m、冲突止于 7 m、空下游 6 m >= 4.5 m），静止前车临时占住下游空间。
    let revision = revision_with_clearance(13.0, true, (1, 7.0), false, false);
    let mut world = install_fixture(Arc::clone(&revision), default_config()).expect("world");
    let routes = yield_routes(&mut world, revision.as_ref());
    let north = routes[1];
    let north_length = approach_length(&world, north);
    // 静止前车停在内部边 12.5 m（车尾 8.0 m > 7.0 m 已清空首门），后车因临时排队被动态拒在门前。
    let blocker = world
        .spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), north, 1, 12_500, 0)
                .with_open_entrance(),
        )
        .expect("blocker");
    let follower = world
        .spawn_vehicle(
            VehicleSpawnInput::new(
                VehicleProfileOrdinal::from_raw(0),
                north,
                0,
                north_length,
                0,
            )
            .with_open_entrance(),
        )
        .expect("follower");
    world.step(TickInput::new(100)).expect("blocked tick");
    assert!(world.conflict_reservation(follower).is_none());
    assert_eq!(
        world
            .latest_conflict_decisions()
            .iter()
            .find(|decision| decision.vehicle() == follower)
            .map(|decision| decision.outcome()),
        Some(laneflow_runtime::ConflictDecisionOutcome::NoGrant(
            laneflow_runtime::ConflictNoGrantReason::DownstreamStorageBoundary
        ))
    );
    // 前车离场后，后车自动获准并完成行程。
    world.despawn_vehicle(blocker).expect("despawn blocker");
    let mut acquired = false;
    for _ in 0..400 {
        world.step(TickInput::new(100)).expect("recover");
        acquired |= world.conflict_reservation(follower).is_some();
        if world
            .vehicle(follower)
            .is_some_and(|state| state.status() == VehicleStatus::Completed)
        {
            break;
        }
    }
    assert!(acquired);
    assert_eq!(
        world.vehicle(follower).expect("follower").status(),
        VehicleStatus::Completed
    );
}

#[test]
fn replace_completed_vehicle_rejects_insufficient_downstream_without_side_effects() {
    let revision = late_waiting_revision(true);
    let mut world = install_fixture(Arc::clone(&revision), default_config()).expect("world");
    let routes = yield_routes(&mut world, revision.as_ref());
    let east = routes[0];
    let north = routes[1];
    // east 路线冲突在 1.5 m 结束，空下游 11.5 m 合法，可以跑完变成 Completed。
    let old = world
        .spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), east, 3, 1_000, 0)
                .with_open_entrance(),
        )
        .expect("spawn at route end");
    world.step(TickInput::new(100)).expect("complete");
    assert_eq!(
        world.vehicle(old).expect("old").status(),
        VehicleStatus::Completed
    );

    let first_gate = world.route_gate(north, 0).expect("first gate").gate();
    let next_gate = world.route_gate(north, 1).expect("next gate").gate();
    let cursor = world.command_cursor();
    let sequence = world.observation_state_sequence();
    let digest_before = world_digest(&world);

    let replaced = world.replace_completed_vehicle(
        old,
        VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), north, 0, 12_000, 0)
            .with_open_entrance(),
    );
    assert_eq!(
        replaced,
        Err(ReplaceError::ConflictDownstreamClearance(
            ConflictDownstreamClearanceError {
                gate_hop: 0,
                gate: first_gate,
                limit: DownstreamClearanceLimit::NextGate {
                    hop: 1,
                    gate: next_gate,
                },
                deficit_mm: 2_500,
            }
        ))
    );
    assert_eq!(world.command_cursor(), cursor);
    assert_eq!(world.observation_state_sequence(), sequence);
    assert_eq!(
        world
            .vehicle(old)
            .expect("old handle remains valid")
            .status(),
        VehicleStatus::Completed
    );
    assert_eq!(world_digest(&world), digest_before);
}

#[test]
fn leave_parking_and_rebind_parking_route_reject_insufficient_downstream_atomically() {
    // 泊位位于 east-entry（冲突门上游），完整覆盖 leave_parking 与 rebind_parking_route。
    let parking_rev =
        compile_road_editing_revision(conflict_road_editing_module_with_shape_and_speed(
            2,
            false,
            true,
            false,
            13.0,
            ConflictPolicyFixture {
                fork_after_exit: true,
                include_long_vehicle: true,
                entry_parking: true,
                clearance: Some((2, 5.0)),
                ..ConflictPolicyFixture::default()
            },
        ));
    let mut parking_world =
        install_fixture(Arc::clone(&parking_rev), default_config()).expect("parking world");
    let invalid_route = register_conflict_edges(
        &mut parking_world,
        &["east-entry", "east-internal", "west-exit"],
    );
    let safe_route = register_conflict_edges(
        &mut parking_world,
        &["east-entry", "east-internal", "west-exit", "continue"],
    );
    let entry_space = ParkingSpaceOrdinal::from_raw(0);
    let long_p = conflict_profile(&parking_rev, "long-vehicle");
    let gate_p = parking_world
        .route_gate(invalid_route, 0)
        .expect("gate")
        .gate();

    // 1. leave_parking 拒绝且不留部分状态。
    let parked = parking_world
        .spawn_parked_vehicle(
            ParkedVehicleSpawnInput::new(long_p, safe_route, 0, 2_000),
            ParkingTarget::ExplicitSpace(entry_space),
        )
        .expect("spawn parked")
        .vehicle;
    let cursor = parking_world.command_cursor();
    let seq = parking_world.observation_state_sequence();
    let leave_result = parking_world.leave_parking(
        parked,
        LeaveParkingTarget::ExplicitSpace {
            space: entry_space,
            route: invalid_route,
            exit_route_occurrence: 0,
        },
    );
    assert_eq!(
        leave_result,
        Err(ParkingError::ConflictDownstreamClearance(
            ConflictDownstreamClearanceError {
                gate_hop: 0,
                gate: gate_p,
                limit: DownstreamClearanceLimit::RouteEnd,
                deficit_mm: 4_000,
            }
        ))
    );
    assert_eq!(
        parking_world.vehicle(parked).expect("parked").status(),
        VehicleStatus::Parked
    );
    assert_eq!(
        parking_world.parking_binding(parked),
        Some(ParkingBinding::Occupied(ParkingTarget::ExplicitSpace(
            entry_space
        )))
    );
    assert_eq!(parking_world.command_cursor(), cursor);
    assert_eq!(parking_world.observation_state_sequence(), seq);

    // 2. rebind_parking_route 拒绝且不留部分状态。
    parking_world.despawn_vehicle(parked).expect("despawn");
    let active = parking_world
        .spawn_vehicle(VehicleSpawnInput::new(long_p, safe_route, 0, 1_000, 0).with_open_entrance())
        .expect("spawn active on safe route");
    parking_world
        .reserve_parking(
            active,
            ReserveParkingTarget::ExplicitSpace {
                space: entry_space,
                entry_route_occurrence: 0,
            },
        )
        .expect("reserve entry space");
    let cursor = parking_world.command_cursor();
    let seq = parking_world.observation_state_sequence();
    let digest_before = world_digest(&parking_world);
    let rebind_result = parking_world.rebind_parking_route(
        active,
        RebindParkingTarget::ExplicitSpace {
            space: entry_space,
            new_route: invalid_route,
            new_current_route_occurrence: 0,
            new_entry_route_occurrence: 0,
        },
    );
    assert_eq!(
        rebind_result,
        Err(ParkingError::ConflictDownstreamClearance(
            ConflictDownstreamClearanceError {
                gate_hop: 0,
                gate: gate_p,
                limit: DownstreamClearanceLimit::RouteEnd,
                deficit_mm: 4_000,
            }
        ))
    );
    assert_eq!(
        parking_world.vehicle(active).expect("active").route(),
        safe_route
    );
    assert_eq!(parking_world.command_cursor(), cursor);
    assert_eq!(parking_world.observation_state_sequence(), seq);
    assert_eq!(world_digest(&parking_world), digest_before);
}

#[test]
fn snapshot_restore_rejects_vehicle_with_insufficient_downstream_clearance() {
    // 同一份修订同时包含 dot(0.1 m) 与 car(4.5 m)，同属 passenger-car 类别。
    // 在 2 m 净空路线上先以合法的 dot 捕获快照，再把快照中车辆的 profile 稳定 ID 替换为 car，
    // restore_lfrs 必须以 ConflictDownstreamClearance 拒绝恢复。
    let revision =
        compile_road_editing_revision(conflict_road_editing_module_with_shape_and_speed(
            2,
            false,
            true,
            false,
            13.0,
            ConflictPolicyFixture {
                late_waiting: true,
                late_claim_crosses: true,
                short_vehicle: true,
                ..ConflictPolicyFixture::default()
            },
        ));
    let mut world = install_fixture(Arc::clone(&revision), default_config()).expect("world");
    let routes = yield_routes(&mut world, revision.as_ref());
    let north = routes[1];
    let dot = conflict_profile(&revision, "dot");
    let car = conflict_profile(&revision, "car");
    let gate0 = world.route_gate(north, 0).expect("gate 0").gate();
    let gate1 = world.route_gate(north, 1).expect("gate 1").gate();

    world
        .spawn_vehicle(VehicleSpawnInput::new(dot, north, 0, 10_000, 0).with_open_entrance())
        .expect("dot fits inside 2 m clearance");
    let bytes = encode_lfrs(&world.capture_snapshot().expect("capture"));
    // 正常快照恢复成功。
    restore_lfrs(
        &bytes,
        Arc::clone(&revision),
        world.committed_source().clone(),
        world.config(),
        world.execution_config(),
        SnapshotRestoreLimits::new(1_048_576, 1_024),
    )
    .expect("valid dot snapshot restores");

    let dot_id: VehicleProfileId = revision.identity().stable_id(dot).expect("dot stable id");
    let car_id: VehicleProfileId = revision.identity().stable_id(car).expect("car stable id");
    let dot_bytes = dot_id.as_untyped().as_bytes();
    let car_bytes = car_id.as_untyped().as_bytes();
    let mut tampered = bytes.clone();
    let pos = tampered
        .windows(dot_bytes.len())
        .position(|window| window == dot_bytes)
        .expect("dot stable id present in snapshot wire");
    tampered[pos..pos + dot_bytes.len()].copy_from_slice(car_bytes);

    let restored = restore_lfrs(
        &tampered,
        revision,
        world.committed_source().clone(),
        world.config(),
        world.execution_config(),
        SnapshotRestoreLimits::new(1_048_576, 1_024),
    );
    assert!(matches!(
        restored,
        Err(SnapshotRestoreError::Vehicle {
            snapshot_vehicle_id: 1,
            error: SpawnError::ConflictDownstreamClearance(ConflictDownstreamClearanceError {
                gate_hop: 0,
                gate,
                limit: DownstreamClearanceLimit::NextGate { hop: 1, gate: next },
                deficit_mm: 2_500,
            }),
        }) if gate == gate0 && next == gate1
    ));
}

#[test]
fn revision_cutover_rejects_shortened_downstream_and_preserves_old_world() {
    let make_module = |internal_m: f64| {
        conflict_road_editing_module_with_shape_and_speed(
            2,
            false,
            true,
            false,
            13.0,
            ConflictPolicyFixture {
                next_gate: true,
                close_internal_m: internal_m,
                clearance: Some((1, 11.0)),
                ..ConflictPolicyFixture::default()
            },
        )
    };
    let (base, shortened, short_diff, short_binding) =
        compile_conflict_cutover_pair(make_module(15.5), make_module(15.499));
    let (_, widened, wide_diff, wide_binding) =
        compile_conflict_cutover_pair(make_module(15.5), make_module(15.501));

    let mut world = install_fixture(Arc::clone(&base), default_config()).expect("base world");
    let routes = yield_routes(&mut world, base.as_ref());
    let vehicle = world
        .spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), routes[0], 0, 10_000, 0)
                .with_open_entrance(),
        )
        .expect("exact 4.5 m downstream fits on base revision");

    let before_generation = world.world_generation();
    let before_digest = world_digest(&world);
    let short_descriptor = NetworkRevisionCutoverDescriptor::new(
        LfcaOriginBinding::from_canonical_origin(*base.canonical_origin()),
        LfcaOriginBinding::from_canonical_origin(*shortened.canonical_origin()),
        Some(short_binding),
        MigrationPolicyKind::CrossRevisionDirect,
        world.world_binding(),
    );
    let cutover_err = match world.prepare_cross_revision_cutover(
        Arc::clone(&shortened),
        published_source(&shortened, "fixture://shortened-downstream"),
        &short_descriptor,
        &short_diff,
        &CutoverPreflightLimits::new(1_048_576),
        &CutoverTransactionLimits::default(),
    ) {
        Ok(_) => panic!("shortened downstream by 1 mm must reject cutover"),
        Err(error) => error,
    };
    assert_eq!(
        cutover_err,
        CutoverError::ConflictDownstreamClearance {
            vehicle: 0,
            error: ConflictDownstreamClearanceError {
                gate_hop: 0,
                gate: world.route_gate(routes[0], 0).unwrap().gate(),
                limit: DownstreamClearanceLimit::NextGate {
                    hop: 1,
                    gate: world.route_gate(routes[0], 1).unwrap().gate(),
                },
                deficit_mm: 1,
            },
        }
    );
    assert_eq!(world.world_generation(), before_generation);
    assert_eq!(world_digest(&world), before_digest);

    // 合法加宽的目标修订可以顺利完成切换，并正常推进完成。
    let wide_descriptor = NetworkRevisionCutoverDescriptor::new(
        LfcaOriginBinding::from_canonical_origin(*base.canonical_origin()),
        LfcaOriginBinding::from_canonical_origin(*widened.canonical_origin()),
        Some(wide_binding),
        MigrationPolicyKind::CrossRevisionDirect,
        world.world_binding(),
    );
    let mut tx = world
        .prepare_cross_revision_cutover(
            Arc::clone(&widened),
            published_source(&widened, "fixture://widened-downstream"),
            &wide_descriptor,
            &wide_diff,
            &CutoverPreflightLimits::new(1_048_576),
            &CutoverTransactionLimits::default(),
        )
        .expect("valid widened revision prepares");
    assert!(tx.pump(&mut world).expect("pump").caught_up);
    let _ = tx.commit(&mut world).expect("commit widened cutover");

    let mut acquired = false;
    for _ in 0..400 {
        world.step(TickInput::new(100)).expect("step after cutover");
        acquired |= world.conflict_reservation(vehicle).is_some();
        if world
            .vehicle(vehicle)
            .is_some_and(|state| state.status() == VehicleStatus::Completed)
        {
            break;
        }
    }
    assert!(acquired);
    assert_eq!(
        world.vehicle(vehicle).expect("vehicle").status(),
        VehicleStatus::Completed
    );
}

#[test]
fn permanent_downstream_error_precedes_retryable_overlap_on_replace_and_leave() {
    // 1. replace_completed_vehicle：入口被他车临时占用时，仍先返回致命的 ConflictDownstreamClearance，
    // 不被可重试的 ReplaceError::Blocked 遮蔽。
    let revision =
        compile_road_editing_revision(conflict_road_editing_module_with_shape_and_speed(
            2,
            false,
            true,
            false,
            13.0,
            ConflictPolicyFixture {
                late_waiting: true,
                late_claim_crosses: true,
                short_vehicle: true,
                ..ConflictPolicyFixture::default()
            },
        ));
    let mut world = install_fixture(Arc::clone(&revision), default_config()).expect("world");
    let routes = yield_routes(&mut world, revision.as_ref());
    let east = routes[0];
    let north = routes[1];
    let dot = conflict_profile(&revision, "dot");
    let car = conflict_profile(&revision, "car");
    let old = world
        .spawn_vehicle(VehicleSpawnInput::new(car, east, 3, 1_000, 0).with_open_entrance())
        .expect("spawn at route end");
    world.step(TickInput::new(100)).expect("complete");
    // 在 north-entry 12 m 放一辆合法短车（dot，0.1 m）占位，使 car 的替换输入与其物理重叠。
    world
        .spawn_vehicle(VehicleSpawnInput::new(dot, north, 0, 12_000, 0).with_open_entrance())
        .expect("occupy north-entry with valid short vehicle");
    let gate0 = world.route_gate(north, 0).expect("gate 0").gate();
    let gate1 = world.route_gate(north, 1).expect("gate 1").gate();
    assert_eq!(
        world.replace_completed_vehicle(
            old,
            VehicleSpawnInput::new(car, north, 0, 12_000, 0).with_open_entrance(),
        ),
        Err(ReplaceError::ConflictDownstreamClearance(
            ConflictDownstreamClearanceError {
                gate_hop: 0,
                gate: gate0,
                limit: DownstreamClearanceLimit::NextGate {
                    hop: 1,
                    gate: gate1,
                },
                deficit_mm: 2_500,
            }
        )),
        "permanent downstream clearance failure must not be masked by retryable Blocked"
    );

    // 2. leave_parking：出口被他车临时占用时，仍先返回 ConflictDownstreamClearance，
    // 不被可重试的 LeavePhysicalOverlap 遮蔽。
    let parking_rev =
        compile_road_editing_revision(conflict_road_editing_module_with_shape_and_speed(
            2,
            false,
            true,
            false,
            13.0,
            ConflictPolicyFixture {
                fork_after_exit: true,
                include_long_vehicle: true,
                entry_parking: true,
                clearance: Some((2, 5.0)),
                ..ConflictPolicyFixture::default()
            },
        ));
    let mut parking_world =
        install_fixture(Arc::clone(&parking_rev), default_config()).expect("parking world");
    let invalid_route = register_conflict_edges(
        &mut parking_world,
        &["east-entry", "east-internal", "west-exit"],
    );
    let safe_route = register_conflict_edges(
        &mut parking_world,
        &["east-entry", "east-internal", "west-exit", "continue"],
    );
    let entry_space = ParkingSpaceOrdinal::from_raw(0);
    let car = conflict_profile(&parking_rev, "car");
    let long = conflict_profile(&parking_rev, "long-vehicle");
    let gate_p = parking_world
        .route_gate(invalid_route, 0)
        .expect("gate")
        .gate();
    // 在 east-entry 4 m 出口锚点放一辆合法车占位。
    parking_world
        .spawn_vehicle(VehicleSpawnInput::new(car, safe_route, 0, 4_000, 0).with_open_entrance())
        .expect("occupy leave anchor");
    let parked = parking_world
        .spawn_parked_vehicle(
            ParkedVehicleSpawnInput::new(long, safe_route, 0, 2_000),
            ParkingTarget::ExplicitSpace(entry_space),
        )
        .expect("spawn parked")
        .vehicle;
    assert_eq!(
        parking_world.leave_parking(
            parked,
            LeaveParkingTarget::ExplicitSpace {
                space: entry_space,
                route: invalid_route,
                exit_route_occurrence: 0,
            },
        ),
        Err(ParkingError::ConflictDownstreamClearance(
            ConflictDownstreamClearanceError {
                gate_hop: 0,
                gate: gate_p,
                limit: DownstreamClearanceLimit::RouteEnd,
                deficit_mm: 4_000,
            }
        )),
        "permanent downstream clearance failure must not be masked by LeavePhysicalOverlap"
    );
}

#[test]
fn cutover_revalidates_later_unpassed_gate_even_while_holding_earlier_reservation() {
    // 保持已持有的 hop=0 及其清空点不变，只改 hop=1 后的出口长度。
    // 第二道门的清空点为 4 m，基线出口恰能再容纳 4.5 m 的车身。
    let make_module = |exit_length_mm| {
        conflict_road_editing_module_with_shape_and_speed(
            2,
            false,
            true,
            false,
            13.0,
            ConflictPolicyFixture {
                next_gate: true,
                clearance: Some((1, 6.0)),
                entry_parking: true,
                exit_length_mm: Some(exit_length_mm),
                ..ConflictPolicyFixture::default()
            },
        )
    };
    let (base, shortened, short_diff, short_binding) =
        compile_conflict_cutover_pair(make_module(8_500), make_module(8_499));
    let (_, widened, wide_diff, wide_binding) =
        compile_conflict_cutover_pair(make_module(8_500), make_module(8_501));
    let mut world = install_fixture(Arc::clone(&base), default_config()).expect("base world");
    let route = register_conflict_edges(&mut world, &["east-entry", "east-internal", "west-exit"]);
    let vehicle = world
        .spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 12_800, 4_000)
                .with_open_entrance(),
        )
        .expect("spawn before first gate");
    world.step(TickInput::new(100)).expect("acquire hop 0");
    let held = world
        .conflict_reservation(vehicle)
        .expect("first reservation");
    assert_eq!(held.admission_gate_hop(), 0);
    let before_digest = world_digest(&world);
    let before_generation = world.world_generation();
    let binding = world.world_binding();
    let descriptor = |target: &SharedNetworkRevision, diff| {
        NetworkRevisionCutoverDescriptor::new(
            LfcaOriginBinding::from_canonical_origin(*base.canonical_origin()),
            LfcaOriginBinding::from_canonical_origin(*target.canonical_origin()),
            Some(diff),
            MigrationPolicyKind::CrossRevisionDirect,
            binding,
        )
    };
    let error = match world.prepare_cross_revision_cutover(
        Arc::clone(&shortened),
        published_source(&shortened, "fixture://shortened-later-gate"),
        &descriptor(&shortened, short_binding),
        &short_diff,
        &CutoverPreflightLimits::new(1_048_576),
        &CutoverTransactionLimits::default(),
    ) {
        Ok(_) => panic!("shortened exit must reject hop 1"),
        Err(error) => error,
    };
    assert_eq!(
        error,
        CutoverError::ConflictDownstreamClearance {
            vehicle: 0,
            error: ConflictDownstreamClearanceError {
                gate_hop: 1,
                gate: world.route_gate(route, 1).expect("second gate").gate(),
                limit: DownstreamClearanceLimit::RouteEnd,
                deficit_mm: 1,
            },
        },
    );
    assert_eq!(world.world_generation(), before_generation);
    assert_eq!(world_digest(&world), before_digest);
    assert_eq!(world.conflict_reservation(vehicle), Some(held));

    // 同一份预约可迁移到出口多 1 mm 的目标修订，排除预约重建先行失败。
    let mut tx = world
        .prepare_cross_revision_cutover(
            Arc::clone(&widened),
            published_source(&widened, "fixture://widened-later-gate"),
            &descriptor(&widened, wide_binding),
            &wide_diff,
            &CutoverPreflightLimits::new(1_048_576),
            &CutoverTransactionLimits::default(),
        )
        .expect("widened exit must allow hop 1");
    assert!(tx.pump(&mut world).unwrap().caught_up);
    let _ = tx.commit(&mut world).expect("commit widened exit");
    assert_eq!(world.conflict_reservation(vehicle), Some(held));
}
