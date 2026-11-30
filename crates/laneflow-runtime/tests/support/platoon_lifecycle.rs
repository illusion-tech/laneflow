use super::*;
use crate::three_car_platoon::recover;

fn route(world: &mut TrafficWorld, keys: &[&str]) -> RouteHandle {
    let edges: Vec<_> = keys.iter().map(|k| edge(&world.revision(), k)).collect();
    world
        .register_route(RouteRegisterInput::new(edges))
        .unwrap()
}

fn selector(world: &TrafficWorld, key: &str) -> VirtualEntryAnchorSelector {
    let revision = world.revision();
    let entries = revision
        .traffic()
        .relations()
        .parking_facility(ParkingFacilityOrdinal::from_raw(0))
        .unwrap();
    let index = entries
        .virtual_entries()
        .iter()
        .position(|a| a.lane_edge() == edge(&revision, key))
        .unwrap();
    VirtualEntryAnchorSelector::from_raw(index as u32)
}

fn park_ahead(world: &mut TrafficWorld, car: VehicleHandle) {
    let entry_anchor = selector(world, "continue");
    world
        .reserve_parking(
            car,
            ReserveParkingTarget::VirtualPool {
                facility: ParkingFacilityOrdinal::from_raw(0),
                entry_anchor,
                entry_route_occurrence: 4,
            },
        )
        .unwrap();
}

fn rebound(
    world: &TrafficWorld,
    route: RouteHandle,
    current: u32,
    entry: u32,
    branch: &str,
) -> RebindParkingTarget {
    RebindParkingTarget::VirtualPool {
        facility: ParkingFacilityOrdinal::from_raw(0),
        new_route: route,
        new_current_route_occurrence: current,
        new_entry_route_occurrence: entry,
        new_entry_anchor: selector(world, branch),
    }
}

fn bytes(world: &TrafficWorld) -> Vec<u8> {
    encode_lfrs(&world.capture_snapshot().unwrap())
}

fn rear_endpoint(world: &TrafficWorld) -> (u32, u32) {
    let image = bytes(world);
    let wire = snapshot_wire::size_prefixed_root_as_runtime_snapshot(&image).unwrap();
    let rows = wire.vehicles();
    let bound = rows.get(rows.len() - 1).conflict_reservation().unwrap();
    let end = bound.downstream_end();
    (end.relative_hop_offset(), end.progress_mm())
}

fn published_state(world: &TrafficWorld) -> (Vec<u8>, u64) {
    (bytes(world), world.command_cursor())
}

fn convoy(clearance: f64, size: usize) -> (TrafficWorld, Vec<VehicleHandle>) {
    let (mut world, _) = scene(ConflictPolicyFixture {
        fork_after_exit: true,
        lifecycle_parking: true,
        close_internal_m: 240.,
        clearance: Some((2, clearance)),
        ..Default::default()
    });
    let path = route(
        &mut world,
        &[
            "prefix",
            "east-entry",
            "east-internal",
            "west-exit",
            "continue",
        ],
    );
    let profile = conflict_profile(&world.revision(), "car");
    let mut cars = Vec::new();
    for tick in 0..550 {
        if cars.len() < size && tick % 35 == 0 {
            let car = world
                .spawn_vehicle(VehicleSpawnInput::new(profile, path, 1, 0, 0))
                .unwrap();
            cars.push(car);
        }
        step(&mut world);
        if cars.len() == size
            && cars
                .iter()
                .all(|v| world.conflict_reservation(*v).is_some())
        {
            return (world, cars);
        }
    }
    panic!("all platoon members must acquire before the first release");
}

#[test]
fn rear_authority_after_leader_clearance_or_removal_survives_trim_and_cold_commands() {
    for remove in [false, true] {
        let (mut world, cars) = convoy(5., 2);
        let (front, rear) = (cars[0], cars[1]);
        let held = world.conflict_reservation(rear).unwrap();
        let trim = route(
            &mut world,
            &["east-entry", "east-internal", "west-exit", "continue"],
        );
        let missing_gate = route(&mut world, &["west-exit", "continue"]);
        let fork = route(
            &mut world,
            &[
                "prefix",
                "east-entry",
                "east-internal",
                "west-exit",
                "branch",
            ],
        );
        park_ahead(&mut world, rear);
        if remove {
            assert!(
                world
                    .despawn_vehicle(front)
                    .unwrap()
                    .conflict_release
                    .is_some()
            );
        } else {
            for _ in 0..550 {
                step(&mut world);
                if world.conflict_reservation(front).is_none() {
                    break;
                }
            }
        }
        assert!(world.conflict_reservation(front).is_none());
        assert_eq!(world.conflict_reservation(rear), Some(held));
        let mut restored = recover(&world, 4);
        for live in [&mut world, &mut restored] {
            // 冷恢复按发布顺序重建进程内句柄，移除前车后尾车可能占用新槽位。
            let rear = *live.live_vehicles().last().unwrap();
            if !remove {
                let front = live.live_vehicles()[0];
                let pos = live.vehicle(front).unwrap();
                assert_eq!(pos.route_edge_index(), 3);
                assert!((9_500..12_000).contains(&pos.progress_mm()));
                let before = published_state(live);
                let early = ReserveParkingTarget::ExplicitSpace {
                    space: ParkingSpaceOrdinal::from_raw(0),
                    entry_route_occurrence: 3,
                };
                assert_eq!(
                    live.reserve_parking(front, early),
                    Err(ParkingError::ConflictTraversalActive)
                );
                assert_eq!(published_state(live), before);
                park_ahead(live, front);
                let before = published_state(live);
                let change = rebound(live, fork, 3, 4, "branch");
                assert_eq!(
                    live.rebind_parking_route(front, change),
                    Err(ParkingError::ConflictTraversalActive)
                );
                assert_eq!(published_state(live), before);
            }
            // Gate 后内部边 240 m、出口 13 m。两车所需终点为出口起点后 16 m。
            assert_eq!(rear_endpoint(live), (3, 3_000));
            let old_cursor = live.vehicle(rear).unwrap().route_edge_index();
            let change = rebound(live, trim, old_cursor - 1, 3, "continue");
            live.rebind_parking_route(rear, change).unwrap();
            assert_eq!(rear_endpoint(live), (3, 3_000));
            let mapped = live.conflict_reservation(rear).unwrap();
            assert_eq!(mapped.admission_gate_hop() + 1, held.admission_gate_hop());
            assert_eq!(
                (
                    mapped.owner(),
                    mapped.acquired_tick(),
                    mapped.downstream_claim_count()
                ),
                (rear, held.acquired_tick(), held.downstream_claim_count())
            );
            for _ in 0..550 {
                let pos = live.vehicle(rear).unwrap();
                if pos.route_edge_index() == 2 && pos.progress_mm() >= 4_500 {
                    break;
                }
                step(live);
            }
            assert_eq!(live.conflict_reservation(rear), Some(mapped));
            let before = published_state(live);
            let change = rebound(live, missing_gate, 0, 1, "continue");
            assert_eq!(
                live.rebind_parking_route(rear, change),
                Err(ParkingError::ConflictTraversalActive)
            );
            assert_eq!(published_state(live), before);
        }
        assert_eq!(bytes(&world), bytes(&restored));
    }
}

#[test]
fn middle_member_can_rebind_downstream_after_fulfilling_the_rears_obligation() {
    let (mut world, cars) = convoy(0.5, 3);
    let (middle, rear) = (cars[1], cars[2]);
    let fork = route(
        &mut world,
        &[
            "prefix",
            "east-entry",
            "east-internal",
            "west-exit",
            "branch",
        ],
    );
    park_ahead(&mut world, middle);
    // 中车义务点为清空点后两辆车的车长与末车最小间距之和。
    let gap = world
        .traffic()
        .relations()
        .vehicle_profile(world.vehicle(rear).unwrap().profile())
        .unwrap()
        .min_gap_mm();
    let required = 500 + 9_000 + gap;
    for _ in 0..550 {
        step(&mut world);
        let pos = world.vehicle(middle).unwrap();
        if pos.route_edge_index() == 3 && pos.progress_mm() > required {
            assert!(world.conflict_reservation(middle).is_none());
            let held = world.conflict_reservation(rear).unwrap();
            let change = rebound(&world, fork, 3, 4, "branch");
            world.rebind_parking_route(middle, change).unwrap();
            assert_eq!(world.vehicle(middle).unwrap().route(), fork);
            assert_eq!(world.conflict_reservation(rear), Some(held));
            let mut restored = recover(&world, 4);
            for _ in 0..550 {
                step(&mut world);
                step(&mut restored);
                if world.vehicle(middle).unwrap().route_edge_index() == 4
                    && world.conflict_reservation(rear).is_none()
                {
                    assert_eq!(bytes(&world), bytes(&restored));
                    return;
                }
            }
            break;
        }
    }
    panic!("middle member must take the branch while the rear completes its passage");
}
