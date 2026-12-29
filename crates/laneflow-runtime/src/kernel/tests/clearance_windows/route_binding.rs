//! 用带受信借道条件的完整路网复核重绑、出库和按邻车重试。
use super::*;
use crate::{ParkingError, ReplaceError, SpawnError};
use laneflow_static_contract::ParkingFacilityOrdinal;

const APPROACH: &[&str] = &["A", "B", "loan-in", "loan-out"];

fn approach(base: Option<&Plan>, seam: f64) -> Plan {
    Plan::build(base, 4_000, 0, true, |n| {
        n.roads[0].1 = seam;
        n.roads
            .extend([("A", -60., -40.), ("B", -40., seam), ("fast", -40., -15.)]);
        n.links
            .extend([("A", "B"), ("B", "loan-in"), ("A", "fast")]);
        n.parking = vec![("fast", 20.), ("loan-out", 20.)];
    })
}

#[test]
fn borrowed_approach_needs_emergency_braking_room_on_restore_and_cutover() {
    use crate::VehicleDesignError::BorrowedBraking;
    let a = approach(None, -25.);
    let b = approach(Some(&a), -30.);
    // B 从 15 降到 10 m/s。12 m/s 在紧急档恰需 5500 mm，余数差带由运动内核处理。
    for (speed, room, fits) in [
        (12_000, 5_500, true),
        (12_000, 5_499, false),
        (15_000, 500, false),
    ] {
        let front = 20_000 - room;
        let mut dst = b.scene(3_000);
        dst.place((APPROACH, 0, front, 0));
        let mut snap = dst.world.capture_snapshot().unwrap();
        snap.vehicles[0].speed_mm_s = speed;
        snap.vehicles[0].carry_um = 999;
        let result = restore(&dst, &snap, dst.world.committed_source().clone());
        let mut src = a.scene(3_000);
        src.place((APPROACH, 0, front, speed));
        let before = src.world.capture_snapshot().unwrap();
        let change = begin(&mut src, &b, 3_000).and_then(|tx| tx.commit(&mut src.world).map(drop));
        if fits {
            let mut restored = result.unwrap();
            change.unwrap();
            for _ in 0..6 {
                restored.step();
                src.step();
                let current = restored.world.capture_snapshot().unwrap();
                restore(
                    &restored,
                    &current,
                    restored.world.committed_source().clone(),
                )
                .unwrap();
            }
        } else {
            assert!(matches!(result, Err(crate::SnapshotRestoreError::Vehicle {
                error: SpawnError::VehicleDesign(BorrowedBraking { index: 1, room_mm, .. }), ..
            }) if room_mm == room));
            assert!(
                matches!(change, Err(crate::CutoverError::VehicleDesign {
                source: BorrowedBraking { index: 1, room_mm, .. }, ..
            }) if room_mm == room),
                "{change:?}"
            );
            assert_eq!(before, src.world.capture_snapshot().unwrap());
        }
    }
}

#[test]
fn parking_rebind_cannot_introduce_an_unreachable_borrowed_speed_drop() {
    let plan = approach(None, -30.);
    for (speed, room, fits) in [
        (12_000, 5_500, true),
        (12_000, 5_499, false),
        (15_000, 500, false),
    ] {
        let mut scene = plan.scene(3_000);
        let (src, _) = scene.input_on(&["A", "fast"], 0, 20_000 - room, speed);
        let (dst, _) = scene.input_on(APPROACH, 0, 0, 0);
        let car = scene.world.spawn_vehicle(src).unwrap();
        let facility = ParkingFacilityOrdinal::from_raw(0);
        let entries = plan
            .revision
            .traffic()
            .relations()
            .parking_facility(facility)
            .unwrap();
        let [entry_anchor, new_entry_anchor] = ["fast", "loan-out"].map(|key| {
            let index = entries
                .virtual_entries()
                .iter()
                .position(|a| a.lane_edge() == scene.edge(key))
                .unwrap();
            crate::VirtualEntryAnchorSelector::from_raw(u32::try_from(index).unwrap())
        });
        scene
            .world
            .reserve_parking(
                car,
                crate::ReserveParkingTarget::VirtualPool {
                    facility,
                    entry_anchor,
                    entry_route_occurrence: 1,
                },
            )
            .unwrap();
        let before = scene.world.capture_snapshot().unwrap();
        let result = scene.world.rebind_parking_route(
            car,
            crate::RebindParkingTarget::VirtualPool {
                facility,
                new_route: dst.route(),
                new_current_route_occurrence: 0,
                new_entry_anchor,
                new_entry_route_occurrence: 3,
            },
        );
        if fits {
            result.unwrap();
        } else {
            assert!(
                matches!(result, Err(ParkingError::VehicleDesign(
                crate::VehicleDesignError::BorrowedBraking { index: 1, room_mm, .. }
            )) if room_mm == room),
                "{result:?}"
            );
            assert_eq!(before, scene.world.capture_snapshot().unwrap());
        }
        let snap = scene.world.capture_snapshot().unwrap();
        restore(&scene, &snap, scene.world.committed_source().clone()).unwrap();
    }
}

#[test]
fn parking_rebind_rechecks_speed_when_the_borrowed_suffix_disappears() {
    let plan = Plan::build(None, 4_000, 0, true, |n| {
        n.roads.extend([("slow", -70., -60.), ("fast", -60., -30.)]);
        n.links.extend([("slow", "fast"), ("fast", "loan-in")]);
        n.parking = vec![("fast", 25.)];
    });
    // 无门接缝上，保留借道后缀时两种游标表示都按快边检查。
    for (cursor, progress, speed) in [(0, 10_000, 10_000), (1, 0, 10_001), (0, 10_000, 10_001)] {
        let mut scene = plan.scene(3_000);
        let (src, _) = scene.input_on(&["slow", "fast", "loan-in", "loan-out"], 0, 10_000, speed);
        let (dst, _) = scene.input_on(&["slow", "fast"], 0, 10_000, speed);
        let input = VehicleSpawnInput::new(src.profile(), src.route(), cursor, progress, speed);
        let car = scene.world.spawn_vehicle(input).unwrap();
        let facility = ParkingFacilityOrdinal::from_raw(0);
        let anchor = crate::VirtualEntryAnchorSelector::from_raw(0);
        scene
            .world
            .reserve_parking(
                car,
                crate::ReserveParkingTarget::VirtualPool {
                    facility,
                    entry_anchor: anchor,
                    entry_route_occurrence: 1,
                },
            )
            .unwrap();
        let before = scene.world.capture_snapshot().unwrap();
        let source = scene.world.committed_source().clone();
        restore(&scene, &before, source.clone()).unwrap();
        let rebound = scene.world.rebind_parking_route(
            car,
            crate::RebindParkingTarget::VirtualPool {
                facility,
                new_route: dst.route(),
                new_current_route_occurrence: cursor,
                new_entry_anchor: anchor,
                new_entry_route_occurrence: 1,
            },
        );
        let after = scene.world.capture_snapshot().unwrap();
        if cursor == 0 && speed > 10_000 {
            assert_eq!(
                rebound,
                Err(ParkingError::RebindSpeedExceedsLimit {
                    occurrence: 0,
                    edge: scene
                        .world
                        .revision()
                        .identity()
                        .stable_id(scene.edge("slow"))
                        .unwrap(),
                })
            );
            assert_eq!(before, after);
        } else {
            rebound.unwrap();
            assert_eq!(scene.world.vehicle(car).unwrap().route(), dst.route());
        }
        restore(&scene, &after, source).unwrap();
    }
}

#[test]
fn ordinary_approach_may_end_protection_before_the_outlet() {
    let plan = Plan::build(None, 4_000, 0, true, |n| {
        n.roads[2] = ("main-in", -40., -10.);
        n.links.retain(|(from, _)| *from != "main-in");
        n.turns.push(("mid", -10., 0.));
        n.paths[1].edges = &["main-in", "mid", "main-out"];
        n.streams[1].exit = (1, 9.);
        n.parking = vec![("main-out", 3.5)];
    });
    // 4.5 m 的车辆，保护点在出口前 1 m。车头恰到 3.5 m 时车尾已清空。
    let mut scene = plan.scene(3_000);
    let (input, _) = scene.input_on(&["main-out"], 0, 3_500, 0);
    let facility = ParkingFacilityOrdinal::from_raw(0);
    let parked = scene
        .world
        .spawn_parked_vehicle(
            crate::ParkedVehicleSpawnInput::new(input.profile(), input.route(), 0, 0),
            crate::ParkingTarget::VirtualPool(facility),
        )
        .unwrap();
    scene
        .world
        .leave_parking(
            parked.vehicle,
            crate::LeaveParkingTarget::VirtualPool {
                facility,
                route: input.route(),
                exit_anchor: crate::VirtualExitAnchorSelector::from_raw(0),
                exit_route_occurrence: 0,
            },
        )
        .unwrap();
    let mut snapshot = scene.world.capture_snapshot().unwrap();
    assert_eq!(snapshot.vehicles[0].progress_mm, 3_500);
    for front in [3_499, 3_500, 3_501, 4_499, 4_500] {
        snapshot.vehicles[0].progress_mm = front;
        let loaded = restore(&scene, &snapshot, scene.world.committed_source().clone());
        assert_eq!(loaded.is_ok(), front >= 3_500, "front {front}");
    }
}

#[test]
fn borrowed_neighbor_errors_name_the_existing_vehicle_and_allow_retry() {
    let plan = Plan::new(None, 8_000, 0, true);
    for first_ahead in [true, false] {
        let mut scene = plan.scene(3_000);
        scene.place((ORDINARY, 0, 68_000, 0));
        assert!(scene.finishes());
        let old = scene.cars[0].vehicle;
        let (tail, _) = scene.input_on(BORROWED, 0, 10_000, 0);
        let (head, _) = scene.input_on(BORROWED, 0, 10_000 + CAR_MM, 0);
        let (existing, candidate) = if first_ahead {
            (head, tail)
        } else {
            (tail, head)
        };
        let neighbor = scene.world.spawn_vehicle(existing).unwrap();
        let before = scene.world.capture_snapshot().unwrap();
        let (spawn, replace) = if first_ahead {
            (
                SpawnError::UnsafeLeader { leader: neighbor },
                ReplaceError::UnsafeLeader { leader: neighbor },
            )
        } else {
            (
                SpawnError::UnsafeFollower { follower: neighbor },
                ReplaceError::UnsafeFollower { follower: neighbor },
            )
        };
        assert_eq!(scene.world.spawn_vehicle(candidate), Err(spawn));
        assert_eq!(before, scene.world.capture_snapshot().unwrap());
        assert_eq!(
            scene.world.replace_completed_vehicle(old, candidate),
            Err(replace)
        );
        assert_eq!(before, scene.world.capture_snapshot().unwrap());
        // 邻车驶离插入位置即可重试，不要求它在本轮信号内完成全程。
        assert!(
            scene
                .until(20_000, |s| {
                    let car = s.world.vehicle(neighbor).unwrap();
                    car.route_edge_index() > 0 || car.progress_mm() >= 25_000
                })
                .is_some()
        );
        scene
            .world
            .replace_completed_vehicle(old, candidate)
            .unwrap();
    }
}
