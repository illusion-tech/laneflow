use super::{Scene, TICK};
use laneflow_runtime::{
    LeaveParkingTarget, ParkedVehicleSpawnInput, ParkingError, ParkingTarget, ReserveParkingTarget,
    RouteRegisterInput, encode_lfrs,
};

#[test]
fn parking_at_the_certified_terminal_front_releases_then_parks() {
    for dt in [100, 4] {
        endpoint_parking(dt);
    }
}

fn endpoint_parking(dt: u64) {
    let tick = laneflow_runtime::TickInput::new(dt);
    let (mut scene, station, upper) = Scene::endpoint_parking(dt);
    assert_eq!(station, 113_748);
    let change = scene.changer(0, "car", 83_750, 10_000);
    let space = scene.space_at(1, station);
    scene
        .world
        .reserve_parking(
            change.vehicle,
            ReserveParkingTarget::ExplicitSpace {
                space,
                entry_route_occurrence: 2,
            },
        )
        .unwrap();
    let req = scene.request(&change);
    let lower = scene
        .world
        .preview_route_handoff_speed_plan(
            &change.binding,
            req.source_index,
            &scene.trial(&change, &req),
            scene.world.config().handoff_driving().unwrap(),
        )
        .unwrap()
        .length_lower_mm()
        * 1000;
    scene.world.step_with_route_handoffs(tick, &[req]).unwrap();
    assert!(scene.held(change.vehicle));
    let mut replay = super::restore(&scene, std::num::NonZeroU32::new(4).unwrap());
    let mut restored_inside = false;
    for _ in 0..(20_000 / dt) {
        let before = scene.world.vehicle(change.vehicle).unwrap().speed_mm_s();
        if !restored_inside
            && scene
                .world
                .vehicle_route_handoffs(change.vehicle)
                .next()
                .is_some_and(|h| h.rear_travel_mm * 1000 >= lower)
        {
            let bytes = encode_lfrs(&scene.world.capture_snapshot().unwrap());
            let snapshot =
                crate::snapshot_wire::size_prefixed_root_as_runtime_snapshot(&bytes).unwrap();
            let rear = snapshot
                .vehicles()
                .get(0)
                .handoffs()
                .get(0)
                .motion()
                .rear_travel_um();
            assert!((lower..upper).contains(&rear));
            replay = super::restore(&scene, std::num::NonZeroU32::new(4).unwrap());
            restored_inside = true;
        }
        let step = scene.world.step(tick).unwrap();
        let speed = scene.world.vehicle(change.vehicle).unwrap().speed_mm_s();
        assert_eq!(
            scene
                .world
                .parking_arrived(change.vehicle, ParkingTarget::ExplicitSpace(space)),
            !step.parking_arrivals().is_empty()
        );
        assert!(u64::from(speed.saturating_sub(before)) <= 2 * dt);
        assert!(
            u64::from(before.saturating_sub(speed)) <= 9 * dt,
            "speed {before} -> {speed} at {dt} ms"
        );
        let resumed = replay.step(tick).unwrap();
        assert_eq!(step.parking_arrivals(), resumed.parking_arrivals());
        assert_eq!(
            encode_lfrs(&scene.world.capture_snapshot().unwrap()),
            encode_lfrs(&replay.capture_snapshot().unwrap())
        );
        if !step.parking_arrivals().is_empty() {
            assert!(dt != 4 || restored_inside);
            assert_eq!(step.parking_arrivals().len(), 1);
            assert!(!scene.held(change.vehicle));
            assert_eq!(scene.front(change.vehicle), station);
            assert_eq!(scene.world.vehicle(change.vehicle).unwrap().speed_mm_s(), 0);
            scene
                .world
                .park_vehicle(change.vehicle, ParkingTarget::ExplicitSpace(space))
                .unwrap();
            replay
                .park_vehicle(change.vehicle, ParkingTarget::ExplicitSpace(space))
                .unwrap();
            return;
        }
    }
    panic!(
        "停车入口 {station} mm，前杠 {} mm，预约 {:?}",
        scene.front(change.vehicle),
        scene.world.vehicle_route_handoffs(change.vehicle).next()
    );
}

#[test]
fn prebooked_target_preserves_braking_room_during_handoff() {
    let mut scene = Scene::fast_parking_target();
    let change = scene.changer(0, "car", 83_750, 30_000);
    let mut request = scene.request(&change);
    request.rear_stations_mm = [80_000, 155_000];
    request.speed_m_s = 30.;
    let tick = laneflow_runtime::TickInput::new(1_000);
    scene
        .world
        .reserve_parking(
            change.vehicle,
            ReserveParkingTarget::ExplicitSpace {
                space: scene.space_at(1, 166_131),
                entry_route_occurrence: 2,
            },
        )
        .unwrap();
    let first = scene
        .world
        .step_with_route_handoffs(tick, &[request])
        .unwrap();
    assert!(first.parking_arrivals().is_empty());
    assert!(scene.held(change.vehicle));
    assert_eq!(
        scene
            .world
            .vehicle(change.vehicle)
            .unwrap()
            .route_edge_index(),
        1
    );
    let mut replay = super::restore(&scene, std::num::NonZeroU32::new(4).unwrap());
    let mut arrivals = 0;
    let mut previous_speed = 30_000;
    for index in 1..=20 {
        let vehicle = scene.world.vehicle(change.vehicle).unwrap();
        let speed = u64::from(vehicle.speed_mm_s());
        let bytes = encode_lfrs(&scene.world.capture_snapshot().unwrap());
        let snapshot =
            crate::snapshot_wire::size_prefixed_root_as_runtime_snapshot(&bytes).unwrap();
        let room = match snapshot.vehicles().get(0).handoffs().iter().next() {
            // 对 (75t, 3.5t³(10−15t+6t²)) 取 4096 段弦长和，向下取整到存档行程单位。
            Some(active) => {
                75_116_502 + (166_131 - 158_750) * 1000 - active.motion().rear_travel_um()
            }
            None => {
                u64::from(166_131 - super::CUT - vehicle.progress_mm()) * 1000
                    - u64::from(vehicle.carry_um())
            }
        };
        assert!(
            speed * speed <= 18 * room,
            "tick {index}: speed {speed}, room {room}"
        );
        assert!(previous_speed <= speed + 9_000);
        previous_speed = speed;
        if index == 2 {
            assert!(speed < 30_000);
        }
        let step = scene.world.step(tick).unwrap();
        let resumed = replay.step(tick).unwrap();
        assert_eq!(step.parking_arrivals(), resumed.parking_arrivals());
        for arrival in step.parking_arrivals() {
            assert_eq!(arrival.vehicle, change.vehicle);
            arrivals += 1;
        }
        assert_eq!(
            encode_lfrs(&scene.world.capture_snapshot().unwrap()),
            encode_lfrs(&replay.capture_snapshot().unwrap())
        );
    }
    assert_eq!(arrivals, 1);
    assert_eq!(scene.front(change.vehicle), 166_131);
    assert_eq!(scene.world.vehicle(change.vehicle).unwrap().speed_mm_s(), 0);
}

#[test]
fn reserved_source_entry_keeps_priority_over_handoff() {
    let mut scene = Scene::new(1);
    let change = scene.changer(0, "car", 83_750, 10_000);
    let source = ReserveParkingTarget::ExplicitSpace {
        space: scene.space_at(0, 348_500),
        entry_route_occurrence: 1,
    };
    scene.world.reserve_parking(change.vehicle, source).unwrap();
    let binding = scene.world.parking_binding(change.vehicle);
    let request = scene.request(&change);
    scene
        .world
        .step_with_route_handoffs(TICK, &[request])
        .unwrap();
    for _ in 0..20 {
        scene.world.step(TICK).unwrap();
    }
    assert!(!scene.held(change.vehicle));
    assert_eq!(scene.world.parking_binding(change.vehicle), binding);
    assert_eq!(
        scene
            .world
            .vehicle(change.vehicle)
            .unwrap()
            .route_edge_index(),
        1
    );
}

#[test]
fn entered_handoff_refuses_later_reservation_on_abandoned_source() {
    let mut scene = Scene::new(1);
    let change = scene.changer(0, "car", 83_750, 10_000);
    let request = scene.request(&change);
    scene
        .world
        .step_with_route_handoffs(TICK, &[request])
        .unwrap();
    assert!(scene.held(change.vehicle));
    let source = ReserveParkingTarget::ExplicitSpace {
        space: scene.space_at(0, 348_500),
        entry_route_occurrence: 1,
    };
    let cursor = scene.world.command_cursor();
    assert_eq!(
        scene.world.reserve_parking(change.vehicle, source),
        Err(ParkingError::HandoffConflict)
    );
    assert_eq!(scene.world.command_cursor(), cursor);
    assert_eq!(scene.world.parking_binding(change.vehicle), None);
}

#[test]
fn parking_at_or_after_handoff_release_uses_the_committed_cursor_for_arrival() {
    for (occurrence, lane, station) in [
        (2, 1, 113_750),
        (2, 1, 113_800),
        (2, 1, 135_000),
        (3, 0, 348_500),
    ] {
        for reserve_first in [true, false] {
            let mut scene = Scene::new(1);
            let change = scene.changer_on(0, "car", 83_750, 10_000, occurrence == 3);
            let target = ReserveParkingTarget::ExplicitSpace {
                space: scene.space_at(lane, station),
                entry_route_occurrence: occurrence,
            };
            if reserve_first {
                scene.world.reserve_parking(change.vehicle, target).unwrap();
            }
            let request = scene.request(&change);
            scene
                .world
                .step_with_route_handoffs(TICK, &[request])
                .unwrap();
            assert!(scene.held(change.vehicle));
            if !reserve_first {
                scene.world.reserve_parking(change.vehicle, target).unwrap();
            }
            // 冷恢复须接受同一横移与停车预约的组合，下一拍起仍按实际游标停车。
            if occurrence == 3 && reserve_first {
                // 预约仍引用同一个物理泊位，但源出现 1 将被放弃。
                let mut bytes =
                    laneflow_runtime::encode_lfrs(&scene.world.capture_snapshot().unwrap());
                let root =
                    crate::snapshot_wire::size_prefixed_root_as_runtime_snapshot(&bytes).unwrap();
                let binding = root.vehicles().get(0).parking().unwrap();
                let offset = crate::wire_table_field_offset(
                    binding._tab,
                    crate::snapshot_wire::ParkingBinding::VT_ENTRY_ROUTE_OCCURRENCE,
                );
                bytes[offset..offset + 4].copy_from_slice(&1_u32.to_le_bytes());
                assert_eq!(
                    laneflow_runtime::restore_lfrs(
                        &bytes,
                        scene.world.revision(),
                        scene.world.profiles().profile_set().clone(),
                        scene.world.committed_source().clone(),
                        scene.world.config(),
                        scene.world.execution_config(),
                        laneflow_runtime::SnapshotRestoreLimits::new(4 << 20, 4096)
                    )
                    .unwrap_err(),
                    laneflow_runtime::SnapshotRestoreError::InvalidHandoffState
                );
            }
            scene.world = super::restore(&scene, std::num::NonZeroU32::MIN);
            let mut cleared = false;
            let mut arrivals = 0;
            for _ in 0..700 {
                let step = scene.world.step(TICK).unwrap();
                if !scene.held(change.vehicle) {
                    cleared = true;
                }
                let vehicle = scene.world.vehicle(change.vehicle).unwrap();
                if !step.parking_arrivals().is_empty() {
                    assert_eq!(step.parking_arrivals().len(), 1);
                    assert_eq!(step.parking_arrivals()[0].vehicle, change.vehicle);
                    assert!(cleared);
                    assert_eq!(
                        (
                            vehicle.route_edge_index(),
                            vehicle.progress_mm(),
                            vehicle.speed_mm_s()
                        ),
                        (occurrence, station - 40_000, 0)
                    );
                    arrivals += 1;
                    break;
                }
                if occurrence == 3 && cleared {
                    break;
                }
            }
            assert!(cleared);
            assert_eq!(arrivals, usize::from(occurrence == 2), "停车入口 {station}");
            assert!(scene.world.parking_binding(change.vehicle).is_some());
            assert!(
                scene
                    .world
                    .step(TICK)
                    .unwrap()
                    .parking_arrivals()
                    .is_empty()
            );
        }
    }
}

#[test]
fn target_parking_before_handoff_release_is_rejected_in_both_orders() {
    for reserve_first in [true, false] {
        let mut scene = Scene::new(1);
        let change = scene.changer(0, "car", 83_750, 10_000);
        let target = ReserveParkingTarget::ExplicitSpace {
            space: scene.space_at(1, 100_000),
            entry_route_occurrence: 2,
        };
        if reserve_first {
            scene.world.reserve_parking(change.vehicle, target).unwrap();
        }
        let request = scene.request(&change);
        scene
            .world
            .step_with_route_handoffs(TICK, &[request])
            .unwrap();
        assert_eq!(scene.held(change.vehicle), !reserve_first);
        if !reserve_first {
            assert_eq!(
                scene.world.reserve_parking(change.vehicle, target),
                Err(ParkingError::HandoffConflict)
            );
        }
    }
}

#[test]
fn terminal_parking_arrival_is_emitted_once_when_an_earlier_vehicle_completes() {
    let mut scene = Scene::at_interval(1, 1000);
    let tick = laneflow_runtime::TickInput::new(1000);
    let straight = scene.straight(2, 325_000, 10_000);
    let change = scene.changer(0, "car", 83_750, 10_000);
    let request = scene.request(&change);
    scene
        .world
        .step_with_route_handoffs(tick, &[request])
        .unwrap();
    scene.world.step(tick).unwrap();
    scene.world.step(tick).unwrap();
    assert!(scene.held(change.vehicle));
    assert_eq!(
        scene.world.vehicle(straight).unwrap().status(),
        laneflow_runtime::VehicleStatus::Active
    );
    let target = ReserveParkingTarget::ExplicitSpace {
        space: scene.space_at(1, 113_800),
        entry_route_occurrence: 2,
    };
    scene.world.reserve_parking(change.vehicle, target).unwrap();
    let released = scene.world.step(tick).unwrap();
    assert_eq!(
        scene.world.vehicle(straight).unwrap().status(),
        laneflow_runtime::VehicleStatus::Completed
    );
    let v = scene.world.vehicle(change.vehicle).unwrap();
    assert!(
        !scene.held(change.vehicle),
        "前杠 {} mm, 速度 {} mm/s",
        scene.front(change.vehicle),
        v.speed_mm_s()
    );
    // 清尾的保守余程可能让前杠提前数毫米停稳，到达观察必须等到实际入口。
    let mut arrival_step = released;
    for _ in 0..8 {
        if !arrival_step.parking_arrivals().is_empty() {
            break;
        }
        assert!(scene.world.vehicle(change.vehicle).unwrap().progress_mm() < 113_800 - super::CUT);
        arrival_step = scene.world.step(tick).unwrap();
    }
    assert_eq!(scene.front(change.vehicle), 113_800);
    assert_eq!(scene.world.vehicle(change.vehicle).unwrap().speed_mm_s(), 0);
    assert_eq!(arrival_step.parking_arrivals().len(), 1);
    assert_eq!(arrival_step.parking_arrivals()[0].vehicle, change.vehicle);
    assert!(
        scene
            .world
            .step(tick)
            .unwrap()
            .parking_arrivals()
            .is_empty()
    );
}

#[test]
fn parking_departure_leaves_the_minimum_stopping_gap_before_a_handoff() {
    // 同一车位，段内后缘在第一拍比重新细分的结果保守 1 mm。
    // 仍用原起点验证原地拒绝再驶出，并独立比较相邻起点的取等与差一毫米。
    for (front, exit_mm, gap_mm, profile_key, can_leave) in [
        (83_750, 79_040, 999, "car", false),
        (83_750, 77_540, 2_499, "car", false),
        (83_750, 80_039, 0, "zero-gap", false),
        (83_751, 79_040, 1_000, "car", false),
        (83_751, 77_541, 2_499, "car", false),
        (83_751, 77_540, 2_500, "car", true),
        (83_751, 80_040, 0, "zero-gap", false),
        (83_751, 80_039, 1, "zero-gap", true),
    ] {
        let mut scene = Scene::new(1);
        let change = scene.changer(0, "car", front, 10_000);
        let request = scene.request(&change);
        scene
            .world
            .step_with_route_handoffs(TICK, &[request])
            .unwrap();
        let bytes = encode_lfrs(&scene.world.capture_snapshot().unwrap());
        let root = crate::snapshot_wire::size_prefixed_root_as_runtime_snapshot(&bytes).unwrap();
        let handoff = root.vehicles().get(0).handoffs().get(0);
        let source = handoff
            .protections()
            .iter()
            .find(|p| p.role() == crate::snapshot_wire::HandoffProtectionRole::Source)
            .unwrap();
        assert_eq!(super::CUT + source.start_mm() - exit_mm, gap_mm);
        let route = scene
            .world
            .register_route(RouteRegisterInput::new(scene.lanes[0].clone()))
            .unwrap();
        let profile = scene
            .world
            .profiles()
            .profile_set()
            .ordinal(crate::profile_id(profile_key))
            .unwrap();
        let space = scene.space_at(0, exit_mm);
        let parked = scene
            .world
            .spawn_parked_vehicle(
                ParkedVehicleSpawnInput::new(profile, route, 1, exit_mm - super::CUT),
                ParkingTarget::ExplicitSpace(space),
            )
            .unwrap()
            .vehicle;
        let before = encode_lfrs(&scene.world.capture_snapshot().unwrap());
        let target = || LeaveParkingTarget::ExplicitSpace {
            space,
            route,
            exit_route_occurrence: 1,
        };
        let leave = scene.world.leave_parking(parked, target());
        if !can_leave {
            assert_eq!(leave, Err(ParkingError::HandoffConflict));
            assert_eq!(
                before,
                encode_lfrs(&scene.world.capture_snapshot().unwrap())
            );
            if front == 83_750 && exit_mm != 79_040 {
                scene.world.step(TICK).unwrap();
                assert!(scene.held(change.vehicle));
                scene.world.leave_parking(parked, target()).unwrap();
                assert_eq!(scene.front(parked), exit_mm);
            }
        } else {
            leave.unwrap();
            assert_eq!(scene.front(parked), exit_mm);
        }
        for _ in 0..60 {
            scene.world.step(TICK).unwrap();
            if !scene.held(change.vehicle) {
                break;
            }
        }
        assert!(!scene.held(change.vehicle));
    }
}

#[test]
fn a_parked_vehicle_can_leave_with_its_tail_at_the_end_of_half_open_downstream_protection() {
    let mut scene = Scene::new(1);
    let change = scene.changer(0, "car", 83_750, 10_000);
    let request = scene.request(&change);
    scene
        .world
        .step_with_route_handoffs(TICK, &[request])
        .unwrap();
    let bytes = encode_lfrs(&scene.world.capture_snapshot().unwrap());
    let root = crate::snapshot_wire::size_prefixed_root_as_runtime_snapshot(&bytes).unwrap();
    let held = root.vehicles().get(0).handoffs().get(0);
    let downstream = held
        .protections()
        .iter()
        .find(|p| p.role() == crate::snapshot_wire::HandoffProtectionRole::Downstream)
        .unwrap();
    let car = scene.world.vehicle(change.vehicle).unwrap();
    let first_clear = super::CUT + downstream.end_mm() + car.length_mm();
    assert_eq!(first_clear, 125_369);
    let route = scene
        .world
        .register_route(RouteRegisterInput::new(scene.lanes[1].clone()))
        .unwrap();
    for exit in [first_clear - 1, first_clear] {
        let space = scene.space_at(1, exit);
        let parked = scene
            .world
            .spawn_parked_vehicle(
                ParkedVehicleSpawnInput::new(car.profile(), route, 1, exit - super::CUT),
                ParkingTarget::ExplicitSpace(space),
            )
            .unwrap()
            .vehicle;
        let leave = scene.world.leave_parking(
            parked,
            LeaveParkingTarget::ExplicitSpace {
                space,
                route,
                exit_route_occurrence: 1,
            },
        );
        if exit < first_clear {
            assert_eq!(leave, Err(ParkingError::HandoffConflict));
        } else {
            leave.unwrap();
            assert_eq!(
                scene.front(parked) - car.length_mm(),
                super::CUT + downstream.end_mm()
            );
        }
    }
    scene.world.step(TICK).unwrap();
}
