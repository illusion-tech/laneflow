use super::*;
use laneflow_compiler::GateInterpretation;
use laneflow_runtime::{ConflictDecisionOutcome, ConflictNoGrantReason, VehicleHandle};

fn edge(revision: &SharedNetworkRevision, key: &str) -> laneflow_static_contract::LaneEdgeOrdinal {
    let id =
        derive_canonical_stable_id_v1(EntityKind::LaneEdge, "city/runtime-conflict", key).unwrap();
    revision
        .identity()
        .ordinal(LaneEdgeId::from_untyped(id))
        .unwrap()
}

fn extend_route(world: &mut TrafficWorld, base: RouteHandle, key: &str) -> RouteHandle {
    let mut edges = world.route_edges(base).unwrap().to_vec();
    edges.push(edge(&world.revision(), key));
    world
        .register_route(RouteRegisterInput::new(edges))
        .unwrap()
}

fn scene(fixture: ConflictPolicyFixture) -> (TrafficWorld, [RouteHandle; 2]) {
    scene_with_conflict(fixture, true)
}

fn scene_with_conflict(
    fixture: ConflictPolicyFixture,
    conflict: bool,
) -> (TrafficWorld, [RouteHandle; 2]) {
    let revision = compile_road_editing_revision(
        conflict_road_editing_module_with_shape_and_speed(2, false, conflict, false, 13., fixture),
    );
    let mut world = install_fixture(
        revision.clone(),
        WorldConfig::try_new(WorldConfigInput {
            vehicle_capacity: 6,
            route_capacity: 6,
            route_edge_occurrence_capacity: 24,
            route_conflict_occurrence_capacity: 8,
            fixed_delta_time_ms: 100,
        })
        .unwrap(),
    )
    .unwrap();
    let routes = [
        ["east-entry", "east-internal", "west-exit"],
        ["north-entry", "north-internal", "south-exit"],
    ]
    .map(|keys| {
        let edges = keys.map(|key| edge(&revision, key));
        world
            .register_route(RouteRegisterInput::new(edges.to_vec()))
            .unwrap()
    });
    (world, routes)
}

fn spawn(
    world: &mut TrafficWorld,
    route: RouteHandle,
    profile: &str,
    progress: u32,
    speed: u32,
) -> VehicleHandle {
    let profile = conflict_profile(&world.revision(), profile);
    world
        .spawn_vehicle(
            VehicleSpawnInput::new(profile, route, 0, progress, speed).with_open_entrance(),
        )
        .unwrap()
}

fn step(world: &mut TrafficWorld) {
    world.step(TickInput::new(100)).unwrap();
}

#[test]
fn staged_leader_grant_preserves_followers_motion_before_it_reaches_the_gate() {
    let run = |conflict| {
        let (mut world, [route, _]) = scene_with_conflict(
            ConflictPolicyFixture {
                short_vehicle: true,
                close_internal_m: 240.,
                clearance: Some((1, 180.)),
                ..Default::default()
            },
            conflict,
        );
        let leader = spawn(&mut world, route, "dot", 12_900, 13_000);
        let follower = spawn(&mut world, route, "dot", 8_500, 4_000);
        assert!(world.conflict_reservation(leader).is_none());
        step(&mut world);
        assert_eq!(world.vehicle(leader).unwrap().route_edge_index(), 1);
        assert_eq!(world.conflict_reservation(leader).is_some(), conflict);
        assert!(world.conflict_reservation(follower).is_none());
        let state = world.vehicle(follower).unwrap();
        assert_eq!(state.route_edge_index(), 0);
        (state.progress_mm(), state.carry_um(), state.speed_mm_s())
    };
    assert_eq!(run(true), run(false));
}

#[test]
fn competing_stream_truncates_an_approaching_platoon_according_to_signal_priority() {
    for (east_leads, rule, aspect, should_wait) in [
        (false, None, SignalAspect::Green, true),
        (
            false,
            Some(GateInterpretation::ProtectedGroup),
            SignalAspect::Green,
            true,
        ),
        (
            true,
            Some(GateInterpretation::ProtectedGroup),
            SignalAspect::Green,
            false,
        ),
        (
            true,
            Some(GateInterpretation::PermissiveGroup),
            SignalAspect::Green,
            true,
        ),
        (
            false,
            Some(GateInterpretation::ProtectedGroup),
            SignalAspect::Red,
            false,
        ),
        (
            false,
            Some(GateInterpretation::ProtectedGroup),
            SignalAspect::Yellow,
            false,
        ),
    ] {
        let (mut world, routes) = scene(ConflictPolicyFixture {
            equal_priority: true,
            right_turn_signal: rule,
            signal_stop_aspect: Some(aspect),
            close_internal_m: 240.,
            clearance: Some((1, 180.)),
            ..Default::default()
        });
        let own = routes[usize::from(!east_leads)];
        let other = routes[usize::from(east_leads)];
        let leader = entered_leader(&mut world, own);
        let contender = spawn(&mut world, other, "car", 13_000, 0);
        step(&mut world);
        assert!(world.conflict_reservation(contender).is_none());
        let bytes = encode_lfrs(&world.capture_snapshot().unwrap());
        let wire = snapshot_wire::size_prefixed_root_as_runtime_snapshot(&bytes).unwrap();
        assert_eq!(
            wire.vehicles().get(1).conflict_eligibility().is_some(),
            aspect == SignalAspect::Green
        );
        let follower = spawn(&mut world, own, "car", 4_500, 3_000);
        let mut stopped = false;
        let mut truncated = false;
        let mut order = Vec::new();
        for _ in 0..650 {
            let before = world.vehicle(follower).unwrap();
            step(&mut world);
            let after = world.vehicle(follower).unwrap();
            if world.conflict_reservation(leader).is_some() {
                assert!(world.conflict_reservation(contender).is_none());
            }
            for car in [contender, follower] {
                if world.conflict_reservation(car).is_some() && !order.contains(&car) {
                    order.push(car);
                }
            }
            if before.route_edge_index() == 0 && after.route_edge_index() == 0 {
                assert!(
                    after.progress_mm() >= before.progress_mm() && after.progress_mm() <= 13_000
                );
                check_approach_motion(before, after);
                stopped |= after.speed_mm_s() == 0 && world.conflict_reservation(leader).is_some();
            }
            truncated |= world.latest_conflict_decisions().iter().any(|d| {
                d.vehicle() == follower
                    && d.outcome()
                        == ConflictDecisionOutcome::NoGrant(ConflictNoGrantReason::PlatoonTruncated)
            });
            if order.contains(&follower) {
                break;
            }
        }
        assert_eq!(
            (stopped, truncated),
            (should_wait, should_wait),
            "{east_leads} {rule:?} {aspect:?} {order:?}"
        );
        if should_wait {
            assert_eq!(order, [contender, follower]);
        } else {
            assert_eq!(order, [follower]);
        }
    }
}

#[test]
fn mixed_gap_platoon_compares_the_external_rear_with_the_leaders_stacked_front() {
    // 在出口 12 m 的停车车长 4.5 m，链首自己的叠放间距为 2.006 m，允许叠放至 5.494 m。
    // 后车长 0.1 m，叠放间距 0.202 m，链首长 4.5 m，叠放总需求为 4.802 m。
    for (clearance_mm, allow) in [(692, true), (693, false)] {
        let (mut world, [route, _]) = scene(ConflictPolicyFixture {
            short_vehicle: true,
            close_internal_m: 240.,
            clearance: Some((2, f64::from(clearance_mm) / 1000.)),
            ..Default::default()
        });
        let exit = world.route_edges(route).unwrap()[2];
        let exit_only = world
            .register_route(RouteRegisterInput::new(vec![exit]))
            .unwrap();
        let external = spawn(&mut world, exit_only, "car", 12_000, 0);
        reserve_exit(&mut world, external, 0);
        let leader = entered_leader(&mut world, route);
        let follower = spawn(&mut world, route, "dot", 4_500, 3_000);
        let mut stopped = false;
        for _ in 0..250 {
            let before = world.vehicle(follower).unwrap();
            step(&mut world);
            let after = world.vehicle(follower).unwrap();
            assert_eq!(
                (
                    world.vehicle(external).unwrap().progress_mm(),
                    world.vehicle(external).unwrap().speed_mm_s()
                ),
                (12_000, 0)
            );
            if world.conflict_reservation(follower).is_some() {
                assert!(allow && world.conflict_reservation(leader).is_some());
                let bytes = encode_lfrs(&world.capture_snapshot().unwrap());
                let wire = snapshot_wire::size_prefixed_root_as_runtime_snapshot(&bytes).unwrap();
                let bound = wire.vehicles().get(2).conflict_reservation().unwrap();
                let target = bound.downstream_end();
                assert_eq!(
                    (target.relative_hop_offset(), target.progress_mm()),
                    (2, 5_494)
                );
                break;
            }
            assert_eq!(after.route_edge_index(), 0);
            assert!(after.progress_mm() >= before.progress_mm());
            check_approach_motion(before, after);
            stopped |= after.speed_mm_s() == 0 && world.conflict_reservation(leader).is_some();
            if stopped && !allow {
                break;
            }
        }
        assert_eq!(world.conflict_reservation(follower).is_some(), allow);
        assert_eq!(stopped, !allow);
    }
}

fn entered_leader(world: &mut TrafficWorld, route: RouteHandle) -> VehicleHandle {
    let leader = spawn(world, route, "car", 12_000, 1_000);
    for _ in 0..80 {
        step(world);
        let state = world.vehicle(leader).unwrap();
        if state.route_edge_index() == 1 && state.progress_mm() >= 8_000 {
            assert!(world.conflict_reservation(leader).is_some());
            return leader;
        }
    }
    panic!("leader did not enter the passage");
}

fn reserve_exit(world: &mut TrafficWorld, car: VehicleHandle, hop: u32) {
    world
        .reserve_parking(
            car,
            ReserveParkingTarget::ExplicitSpace {
                space: ParkingSpaceOrdinal::from_raw(0),
                entry_route_occurrence: hop,
            },
        )
        .unwrap();
}

#[test]
fn stacked_front_respects_each_members_parking_boundary_and_the_shared_route_prefix() {
    for (clearance_mm, parked_leader, parked_follower, fork, allow) in [
        (7_198, true, false, false, true),
        (7_199, true, false, false, false),
        // 后车仅需到达 F + 0.1 m；链首跨过后车的停车入口仍可通过。
        (7_201, false, true, false, true),
        (11_901, false, true, false, false),
        // 两条路线在出口 13 m 后分离。叠放终点位于接缝时仍共享整个必要区段。
        (8_198, false, false, true, true),
        (8_199, false, false, true, false),
    ] {
        let (mut world, [base, _]) = scene(ConflictPolicyFixture {
            short_vehicle: true,
            close_internal_m: 240.,
            fork_after_exit: true,
            clearance: Some((2, f64::from(clearance_mm) / 1000.)),
            ..Default::default()
        });
        let [head_route, tail_route] = ["continue", if fork { "branch" } else { "continue" }]
            .map(|key| extend_route(&mut world, base, key));
        let leader = entered_leader(&mut world, head_route);
        if parked_leader {
            reserve_exit(&mut world, leader, 2);
        }
        let follower = spawn(&mut world, tail_route, "dot", 4_500, 3_000);
        if parked_follower {
            reserve_exit(&mut world, follower, 2);
        }
        let mut resolved = false;
        for _ in 0..220 {
            let before = world.vehicle(follower).unwrap();
            step(&mut world);
            assert!(world.conflict_reservation(leader).is_some());
            let after = world.vehicle(follower).unwrap();
            if world.conflict_reservation(follower).is_some() {
                assert!(allow, "{clearance_mm} {fork}");
                resolved = true;
                break;
            }
            assert_eq!(after.route_edge_index(), 0);
            check_approach_motion(before, after);
            if after.speed_mm_s() == 0 {
                assert!(!allow, "{clearance_mm} {fork}");
                resolved = true;
                break;
            }
        }
        assert!(resolved);
    }
}

#[test]
fn merging_stream_waits_for_the_followers_extended_claim_on_the_shared_exit() {
    let revision = compile_road_editing_revision_with_limits(
        shared_downstream_module(SharedExitLayout::Platoon),
        CompileProfile::single_network_1m_stable_entities(),
    );
    let long = ["east-entry", "east-internal", "west-exit"]
        .map(|key| edge(&revision, key))
        .to_vec();
    let short = ["west-approach", "west-exit"]
        .map(|key| edge(&revision, key))
        .to_vec();
    let mut world = install_fixture(
        revision,
        WorldConfig::try_new(WorldConfigInput {
            vehicle_capacity: 4,
            route_capacity: 4,
            route_edge_occurrence_capacity: 16,
            route_conflict_occurrence_capacity: 16,
            fixed_delta_time_ms: 100,
        })
        .unwrap(),
    )
    .unwrap();
    let main = world.register_route(RouteRegisterInput::new(long)).unwrap();
    let merge = world
        .register_route(RouteRegisterInput::new(short))
        .unwrap();
    let leader = spawn(&mut world, main, "dot", 13_000, 0);
    for _ in 0..80 {
        step(&mut world);
        if world.vehicle(leader).unwrap().route_edge_index() == 1
            && world.vehicle(leader).unwrap().progress_mm() > 3_000
        {
            break;
        }
    }
    let follower = spawn(&mut world, main, "car", 13_000, 0);
    for _ in 0..20 {
        step(&mut world);
        if world.conflict_reservation(follower).is_some() {
            break;
        }
    }
    assert!(
        world.conflict_reservation(follower).is_some()
            && world.conflict_reservation(leader).is_some()
    );
    let rival = spawn(&mut world, merge, "dot", 12_500, 700);
    let mut denied = false;
    let mut stopped = false;
    for _ in 0..250 {
        let held = world.conflict_reservation(follower).is_some();
        let before = world.vehicle(rival).unwrap();
        step(&mut world);
        if held {
            let rival_state = world.vehicle(rival).unwrap();
            assert_eq!(rival_state.route_edge_index(), 0);
            assert!(rival_state.progress_mm() <= 13_000);
            check_approach_motion(before, rival_state);
            stopped |= rival_state.speed_mm_s() == 0;
            denied |= world.latest_conflict_decisions().iter().any(|d| {
                d.vehicle() == rival
                    && d.outcome()
                        == ConflictDecisionOutcome::NoGrant(
                            ConflictNoGrantReason::DownstreamClaimConflict,
                        )
            });
        }
        if world.conflict_reservation(rival).is_some() {
            assert!(denied && stopped && !held);
            return;
        }
    }
    panic!("merging vehicle did not cross after release");
}
fn check_approach_motion(
    before: laneflow_runtime::VehicleState,
    after: laneflow_runtime::VehicleState,
) {
    let v = u64::from(before.speed_mm_s());
    let end = u64::from(after.speed_mm_s());
    assert!(v <= end + 400);
    let position = |s: laneflow_runtime::VehicleState| {
        u64::from(s.progress_mm()) * 1000 + u64::from(s.carry_um())
    };
    let travel = position(after) - position(before);
    // 100 ms 内以 4 m/s² 紧急制动仍至少行驶的距离，单位为微米。
    let minimum = if v >= 400 { (v - 200) * 100 } else { v * v / 8 };
    assert!(
        travel + 1 >= minimum,
        "travel={travel}, minimum={minimum}, v={v}, end={end}"
    );
}

#[test]
fn follower_obeys_its_own_red_and_stoppable_yellow_while_the_leader_holds_the_passage() {
    for aspect in [SignalAspect::Red, SignalAspect::Yellow] {
        let (mut world, [route, _]) = scene(ConflictPolicyFixture {
            right_turn_signal: Some(GateInterpretation::ProtectedGroup),
            signal_stop_aspect: Some(aspect),
            signal_cycle_ms: Some([10_000, 5_000]),
            close_internal_m: 240.,
            clearance: Some((1, 180.)),
            ..Default::default()
        });
        for _ in 0..100 {
            step(&mut world);
        }
        let leader = entered_leader(&mut world, route);
        while world.tick_index() < 150 {
            step(&mut world);
        }
        let follower = spawn(&mut world, route, "car", 4_500, 3_000);
        let mut stopped = false;
        while world.tick_index() < 250 {
            let before = world.vehicle(follower).unwrap();
            step(&mut world);
            let after = world.vehicle(follower).unwrap();
            assert_eq!(after.route_edge_index(), 0);
            assert!(world.conflict_reservation(follower).is_none());
            assert!(world.conflict_reservation(leader).is_some());
            check_approach_motion(before, after);
            stopped |= after.speed_mm_s() == 0;
        }
        assert!(stopped);
        for _ in 0..50 {
            step(&mut world);
            if world.conflict_reservation(follower).is_some() {
                break;
            }
        }
        assert!(world.conflict_reservation(follower).is_some());
    }
}

#[test]
fn a_middle_members_parking_stop_bounds_admission_of_the_third_vehicle() {
    for (clearance, allowed) in [(7.198, true), (7.199, false)] {
        let (mut world, [base, _]) = scene(ConflictPolicyFixture {
            short_vehicle: true,
            close_internal_m: 240.,
            fork_after_exit: true,
            clearance: Some((2, clearance)),
            ..Default::default()
        });
        let route = extend_route(&mut world, base, "continue");
        let leader = entered_leader(&mut world, route);
        let middle = entered_leader(&mut world, route);
        reserve_exit(&mut world, middle, 2);
        let tail = spawn(&mut world, route, "dot", 4_500, 3_000);
        let mut outcome = None;
        for _ in 0..180 {
            let before = world.vehicle(tail).unwrap();
            step(&mut world);
            assert!(
                world.conflict_reservation(leader).is_some()
                    && world.conflict_reservation(middle).is_some()
            );
            if world.conflict_reservation(tail).is_some() {
                outcome = Some(true);
                break;
            }
            let after = world.vehicle(tail).unwrap();
            assert_eq!(after.route_edge_index(), 0);
            check_approach_motion(before, after);
            if after.speed_mm_s() == 0 {
                outcome = Some(false);
                break;
            }
        }
        assert_eq!(outcome, Some(allowed));
    }
}

#[path = "platoon_lifecycle.rs"]
mod lifecycle;
