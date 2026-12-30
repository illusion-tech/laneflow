//! 限时清空 §4.4。受保护两条流不变，只换外部设施、跨越规则及其接入位置。
use super::*;
use crate::{
    LeaveParkingTarget, ParkingTarget, ReserveParkingTarget, VirtualEntryAnchorSelector,
    VirtualExitAnchorSelector,
};
use laneflow_static_contract::ParkingFacilityOrdinal;

fn distant(mut j: Junction) -> Junction {
    for x in [50_000, 46_500, 75_000] {
        let entry = j.roads.len();
        j.roads.push(road(4, [x, -30_000], Heading::North));
        j.roads.push(road(4, [x, 30_000], Heading::North));
        j.paths.push(Movement {
            entry,
            exit: entry + 1,
            ..j.paths[1]
        });
        let signal = j.signal.as_mut().unwrap();
        signal.path_groups.push(0);
        signal.clearance.push(signal.clearance[1]);
    }
    j.accesses.push(turn::Access {
        sides: vec![(4, 14_000, 15_000), (6, 14_000, 15_000)],
        trace: Rectangle {
            min: [46_400, -45_000],
            max: [50_100, -44_000],
        },
        parking: false,
    });
    let mut parking = parking::with_pool().accesses.remove(0);
    parking.sides[0].0 = 8;
    parking.trace.min[0] += 75_000;
    parking.trace.max[0] += 75_000;
    j.accesses.push(parking);
    j
}

fn add_pool(j: &mut Junction) {
    let mut pool = parking::with_pool().parking.unwrap();
    for point in pool.entries.iter_mut().chain(&mut pool.exits) {
        point.access = 1;
    }
    j.parking = Some(pool);
}

fn change_target(source: &Trial, target: &Trial) {
    let unproved = TrafficWorld::install(input(target, profiles(), 1)).unwrap();
    let fresh = checked(target, profiles(), 3);
    assert!(matches!(
        crate::restore_lfrs(
            &crate::encode_lfrs(&unproved.capture_snapshot().unwrap()),
            fresh.revision,
            fresh.profiles,
            fresh.source,
            fresh.config,
            fresh.execution,
            crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
        ),
        Err(crate::SnapshotRestoreError::Install(
            InstallError::Clearance(ClearanceError::Missing { .. })
        ))
    ));
    assert!(matches!(
        TrafficWorld::install(checked(target, profiles(), 1)),
        Err(InstallError::Clearance(ClearanceError::Missing { .. }))
    ));
    let mut w = start(source, 0, 0, 1_000);
    w.step(TickInput::new(STEP)).unwrap();
    assert_eq!(w.state.conflict_read().duties().len(), 2);
    let before = w.capture_snapshot().unwrap();
    let binding = w.world_binding();
    let events = w.latest_transition_events().to_vec();
    let diff = target.diff_from(source).unwrap();
    assert!(matches!(
        revisions::prepare_input(&mut w, checked(target, profiles(), 1), &diff),
        Err(crate::CutoverError::PolicyInstall(InstallError::Clearance(
            ClearanceError::Missing { .. }
        )))
    ));
    assert_eq!(w.capture_snapshot().unwrap(), before);
    assert_eq!(binding, w.world_binding());
    assert_eq!(events, w.latest_transition_events());
    let mut cold = resume(source, &w);
    drain(source, &mut w, &mut cold, 0, true);
}

#[test]
fn either_parking_anchor_on_the_path_invalidates_the_target_even_if_unused() {
    let mut j = distant(junction_with_room(ROOM));
    add_pool(&mut j);
    j.crossing = Some(0);
    j.accesses.push(parking::with_pool().accesses.remove(0));
    let good = compile(&j);
    for entry in [false, true] {
        let mut bad = j.clone();
        let pool = bad.parking.as_mut().unwrap();
        if entry {
            pool.entries.last_mut().unwrap().access = 2;
        } else {
            pool.exits[0].access = 2;
        }
        let target = compile(&bad);
        assert_eq!(target.paths(), good.paths());
        assert_eq!(target.zones(), good.zones());
        assert_eq!(target.signal(), good.signal());
        change_target(&good, &target);
    }
}

#[test]
fn a_permit_touching_the_right_lane_fails_without_any_registered_handoff() {
    let mut j = junction_with_room(ROOM);
    j.roads.push(road(1, [3_500, -30_000], Heading::North));
    j.roads.push(road(4, [3_500, 30_000], Heading::North));
    j.paths.push(Movement {
        entry: 4,
        exit: 5,
        ..j.paths[1]
    });
    let signal = j.signal.as_mut().unwrap();
    signal.path_groups.push(0);
    signal.clearance.push(signal.clearance[1]);
    j.accesses.push(turn::Access {
        sides: vec![(4, 14_000, 15_000), (0, 14_000, 15_000)],
        trace: Rectangle {
            min: [-100, -45_000],
            max: [3_600, -44_000],
        },
        parking: false,
    });
    let source = compile(&j);
    j.crossing = Some(0);
    let target = compile(&j);
    assert_eq!(target.paths(), source.paths());
    assert_eq!(target.zones(), source.zones());
    assert_eq!(target.signal(), source.signal());
    change_target(&source, &target);
}

#[test]
fn remote_permit_and_parking_are_isolated_for_both_terminal_bounds() {
    for base in [terminal_junction(8_500), junction_with_room(ROOM)] {
        let mut j = distant(base);
        let baseline = compile(&j);
        assert_eq!(baseline.zones().len(), 1);
        TrafficWorld::install(checked(&baseline, profiles(), 1)).unwrap();
        for (cross, pool) in [(true, false), (false, true), (true, true)] {
            j.crossing = cross.then_some(0);
            if pool {
                add_pool(&mut j);
            }
            let trial = compile(&j);
            assert_eq!(trial.paths(), baseline.paths());
            assert_eq!(trial.zones(), baseline.zones());
            assert_eq!(trial.signal(), baseline.signal());
            let w = TrafficWorld::install(checked(&trial, profiles(), 1)).unwrap();
            assert_eq!(w.revision().station_mapping().has_crossing_permits(), cross);
        }
    }
}

fn compare_queue(
    w: &TrafficWorld,
    t: &Trial,
    control: &TrafficWorld,
    baseline: &Trial,
    i: usize,
    last: u64,
) -> u64 {
    let now = rank(w, t, i);
    assert_eq!(now, rank(control, baseline, i));
    assert!(now < last || last == 0 && now == 0);
    let deadline = |world: &TrafficWorld| {
        world
            .state
            .clearance_windows(owner(world))
            .map(|c| c.original.deadline_ms)
    };
    assert_eq!(deadline(w), deadline(control));
    for n in 0..3 {
        let state = |world: &TrafficWorld, trial: &Trial| {
            let v = world.vehicle(world.state.committed.live_order[n]).unwrap();
            (front(trial, i, v), v.speed_mm_s(), v.carry_um(), v.status())
        };
        assert_eq!(state(w, t), state(control, baseline));
    }
    now
}

#[test]
fn isolated_edits_in_both_orders_preserve_the_original_duties() {
    let mut j = distant(junction_with_room(ROOM));
    add_pool(&mut j);
    let trials = [12_000, 14_000, 16_000].map(|offset| {
        j.parking.as_mut().unwrap().exits[0].front_mm = offset;
        j.crossing = (offset != 14_000).then_some(0);
        compile(&j)
    });
    for order in [[0, 1, 2], [2, 1, 0]] {
        let initial = &trials[order[0]];
        let mut control = start(initial, 0, 0, 1_000);
        let mut w = start(initial, 0, 0, 1_000);
        for world in [&mut w, &mut control] {
            world.step(TickInput::new(STEP)).unwrap();
        }
        let mut last = rank(&w, initial, 0);
        let original = w.state.clearance_windows(owner(&w)).unwrap().original;
        assert_eq!(w.state.conflict_read().duties().len(), 2);
        for (pair, remaining) in order.windows(2).zip([1, 0]) {
            let next = &trials[pair[1]];
            let diff = next.diff_from(&trials[pair[0]]).unwrap();
            let mut tx =
                revisions::prepare_input(&mut w, checked(next, profiles(), 1), &diff).unwrap();
            for world in [&mut w, &mut control] {
                world.step(TickInput::new(STEP)).unwrap();
            }
            tx.pump(&mut w).unwrap();
            let _events = tx.commit(&mut w).unwrap();
            assert_eq!(
                w.state.clearance_windows(owner(&w)).unwrap().original,
                original
            );
            // 追赶时前车可能已到位，按同拍未切换的队列核对剩余义务，不能复活已兑现的目标。
            let expected = control.state.conflict_read().duties();
            assert_eq!(expected.len(), remaining);
            assert_eq!(w.state.conflict_read().duties(), expected);
            last = compare_queue(&w, next, &control, initial, 0, last);
            eprintln!(
                "isolated change={pair:?} duties={} rank={last}",
                expected.len()
            );
            let cold = resume(next, &w);
            assert_eq!(rank(&cold, next, 0), last);
        }
        let last_trial = &trials[order[2]];
        let mut cold = resume(last_trial, &w);
        drain(last_trial, &mut w, &mut cold, 0, true);
    }
}

#[test]
fn remote_parking_and_reentry_do_not_change_the_clearance_or_its_deadline() {
    let mut j = distant(junction_with_room(ROOM));
    let baseline = compile(&j);
    j.crossing = Some(0);
    add_pool(&mut j);
    let t = compile(&j);
    for i in [0, 1] {
        let mut w = TrafficWorld::install(checked(&t, profiles(), 1)).unwrap();
        let routes = populate(&mut w, &t, i, 0, 1_000);
        let mut control = start(&baseline, i, 0, 1_000);
        let car = spawn(&mut w, routes[4], 0, 9_000, 0);
        let facility = ParkingFacilityOrdinal::from_raw(0);
        let target = ParkingTarget::VirtualPool(facility);
        let mut cold = resume(&t, &w);
        let mut last = u64::MAX;
        let mut parked = None;
        let mut release = None;
        for tick in 1..=800 {
            for world in [&mut control, &mut w, &mut cold] {
                world.step(TickInput::new(STEP)).unwrap();
            }
            matrix::equal(&w, &cold);
            let now = compare_queue(&w, &t, &control, &baseline, i, last);
            if tick == 1 {
                assert_eq!(w.state.conflict_read().duties().len(), 2);
                for world in [&mut w, &mut cold] {
                    let remote = world.state.committed.live_order[3];
                    world
                        .reserve_parking(
                            remote,
                            ReserveParkingTarget::VirtualPool {
                                facility,
                                entry_anchor: VirtualEntryAnchorSelector::from_raw(0),
                                entry_route_occurrence: 0,
                            },
                        )
                        .unwrap();
                }
                cold = resume(&t, &w);
            }
            if parked.is_none() && w.parking_arrived(car, target) {
                assert!(now > 0);
                for world in [&mut w, &mut cold] {
                    let remote = world.state.committed.live_order[3];
                    let route = world.vehicle(remote).unwrap().route();
                    world.park_vehicle(remote, target).unwrap();
                    world
                        .leave_parking(
                            remote,
                            LeaveParkingTarget::VirtualPool {
                                facility,
                                route,
                                exit_anchor: VirtualExitAnchorSelector::from_raw(0),
                                exit_route_occurrence: 0,
                            },
                        )
                        .unwrap();
                }
                parked = Some(tick);
                matrix::equal_state(&w, &cold);
                cold = resume(&t, &w);
            }
            assert_eq!(rank(&w, &t, i), now);
            if now == 0 && last > 0 {
                assert!(parked.is_some());
                release = Some(tick);
                cold = resume(&t, &w);
            }
            last = now;
            if drained(&w) && drained(&control) {
                assert!(drained(&cold));
                eprintln!(
                    "isolated path={i} parking={} release={} drained={tick}",
                    parked.unwrap(),
                    release.unwrap()
                );
                break;
            }
        }
        assert!(drained(&w) && drained(&control));
    }
}

#[test]
fn an_active_external_handoff_cannot_reach_the_protected_queue() {
    use crate::{RouteHandoffOccurrence, RouteHandoffRequest};
    use laneflow_static_network::{BoundaryOwner, vehicle::GeometryWorkLimits};

    let mut j = distant(junction_with_room(ROOM));
    for index in [4, 6] {
        j.roads[index].outside_mm = 80_000;
    }
    j.pavement.min[1] = -120_000;
    // 进口从远端向路口行驶。到边界的 10..65 m 对应车道站位 15..70 m。
    j.accesses[0].sides = vec![(4, 10_000, 65_000), (6, 10_000, 65_000)];
    j.accesses[0].trace.min[1] = -95_000;
    j.accesses[0].trace.max[1] = -40_000;
    let limits = CompileProfile::single_network_1m_stable_entities();
    assert!(matches!(
        turn::verify(std::slice::from_ref(&j), &limits, u64::MAX),
        Err(turn::Failure::Intrusion(2, ..))
    ));
    // 整个窗口外移 5 m，延长进口，保持车道站位和横移距离不变。
    for index in [4, 6] {
        j.roads[index].outside_mm += 5_000;
    }
    j.accesses[0].sides = vec![(4, 15_000, 70_000), (6, 15_000, 70_000)];
    j.accesses[0].trace.min[1] -= 5_000;
    j.accesses[0].trace.max[1] -= 5_000;
    // 同走廊第三条短车道会切分两侧，不能把分段后的窗口当成一条连续许可。
    j.crossing = Some(0);
    assert!(matches!(
        turn::verify(std::slice::from_ref(&j), &limits, u64::MAX),
        Err(turn::Failure::Topology(6))
    ));
    j.roads[8].corridor = 5;
    j.roads[9].corridor = 5;
    j.crossing = None;
    let baseline = compile(&j);
    j.crossing = Some(0);
    let t = compile(&j);
    let setup = |workers| revisions::handoff_input(checked(&t, profiles(), workers));
    assert_eq!(t.paths(), baseline.paths());
    assert_eq!(t.zones(), baseline.zones());
    assert_eq!(t.signal(), baseline.signal());
    let mut w = TrafficWorld::install(setup(1)).unwrap();
    populate(&mut w, &t, 0, 0, 1_000);
    let mut control = start(&baseline, 0, 0, 1_000);
    let root = w.revision();
    let source = root
        .identity()
        .ordinal(t.paths()[2].route_edges()[0])
        .unwrap();
    let relations = root.traffic().relations();
    let lane = relations.lane_edge_authoring_lane(source).unwrap();
    let window = RouteHandoffOccurrence {
        revision: root.network_revision(),
        source_index: 0,
        owner: BoundaryOwner::Section(relations.authoring_section(lane).unwrap()),
        left_index: 0,
        stations_mm: [16_000, 69_000],
    };
    let mut edges = vec![source];
    edges.extend(
        t.paths()[3]
            .route_edges()
            .iter()
            .map(|&id| root.identity().ordinal(id).unwrap()),
    );
    let route = w
        .register_route(RouteRegisterInput::new(edges).with_handoffs(vec![window]))
        .unwrap();
    let vehicle = spawn(&mut w, route, 0, 23_750, 1_000);
    let request = RouteHandoffRequest {
        vehicle,
        route,
        revision: window.revision,
        source_index: 0,
        station_window_mm: [15_000, 70_000],
        rear_stations_mm: [20_000, 50_000],
        speed_m_s: 1.,
        limits: GeometryWorkLimits::STANDARD,
    };
    w.step_with_route_handoffs(TickInput::new(STEP), &[request])
        .unwrap();
    control.step(TickInput::new(STEP)).unwrap();
    assert!(w.vehicle_route_handoffs(vehicle).next().is_some());
    assert_eq!(w.state.conflict_read().duties().len(), 2);
    let mut last = compare_queue(&w, &t, &control, &baseline, 0, u64::MAX);
    let mut cold = matrix::resume_input(&w.capture_snapshot().unwrap(), setup(3));
    let mut front_handed = false;
    for tick in 2..=1_000 {
        for world in [&mut w, &mut cold, &mut control] {
            world.step(TickInput::new(STEP)).unwrap();
        }
        matrix::equal(&w, &cold);
        let now = compare_queue(&w, &t, &control, &baseline, 0, last);
        if last > 0 && now == 0 {
            assert!(w.vehicle_route_handoffs(vehicle).next().is_some());
            eprintln!("isolated active handoff release={tick}");
        }
        last = now;
        if !front_handed
            && w.vehicle_route_handoffs(vehicle)
                .any(|h| h.front_handed_off)
        {
            cold = matrix::resume_input(&w.capture_snapshot().unwrap(), setup(3));
            front_handed = true;
        }
        if drained(&w) && drained(&control) {
            assert!(drained(&cold) && front_handed);
            assert!(w.vehicle_route_handoffs(vehicle).next().is_none());
            eprintln!("isolated handoff drained={tick}");
            return;
        }
    }
    panic!("external handoff did not finish")
}
