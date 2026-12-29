//! 预约恢复保留门出现、整拍预算和逻辑车辆顺序。
use super::*;

#[test]
fn a_reservation_requires_the_vehicle_to_have_crossed_the_gate() {
    let plan = Plan::new(None, 4_000, 0, true);
    for route in [ORDINARY, BORROWED] {
        let mut scene = plan.scene(3_000);
        scene.place((route, 0, 29_500, 8_000));
        scene.step();
        assert!(scene.holds(0));
        let mut snap = scene.world.capture_snapshot().unwrap();
        for (edge, progress) in [(1, 0), (0, 29_999), (0, 30_000)] {
            let v = &mut snap.vehicles[0];
            v.route_edge_index = edge;
            v.progress_mm = progress;
            v.carry_um = 0;
            let loaded = restore(&scene, &snap, scene.world.committed_source().clone());
            if edge == 1 {
                assert_eq!(loaded.unwrap().world.capture_snapshot().unwrap(), snap);
            } else {
                assert!(matches!(
                    loaded,
                    Err(crate::SnapshotRestoreError::InvalidConflictAuthority { .. })
                ));
            }
        }
    }
}

#[test]
fn cold_restore_needs_at_least_one_tick_to_release_a_live_reservation() {
    for (shortfall, clear) in [(0, 4_000), (0, 3_999), (0, 3_925), (1, 3_999), (75, 3_925)] {
        let plan = Plan::new(None, 4_000, 4_900 + shortfall, true);
        let mut scene = plan.scene(clear);
        scene.place((ORDINARY, 0, 19_000, 10_000));
        for _ in 0..11 {
            scene.step();
        }
        let vehicle = scene.cars[0].vehicle;
        let window = scene.world.state.clearance_windows(vehicle).unwrap();
        assert_eq!(window.original.deadline_ms, 5_100 - shortfall);
        let mut snap = scene.world.capture_snapshot().unwrap();
        snap.tick = 50;
        snap.time_ms = 5_000;
        // 车尾距最后一个保护点 100 mm。恰剩一拍时，确实能在该拍释放。
        snap.vehicles[0].progress_mm = 8_400;
        let loaded = restore(&scene, &snap, scene.world.committed_source().clone());
        if shortfall == 0 && clear == 4_000 {
            let mut after = loaded.unwrap();
            let owner = after.world.state.committed.live_order[0];
            after.step();
            assert!(after.world.conflict_reservation(owner).is_none());
            assert!(after.world.state.clearance_windows(owner).is_none());
        } else {
            assert!(matches!(
                loaded,
                Err(crate::SnapshotRestoreError::Install(
                    InstallError::Clearance(ClearanceError::Deadline(_))
                ))
            ));
        }
    }
}

#[test]
fn cutover_checks_time_left_after_catch_up_even_with_a_short_continuation_bound() {
    let a = Plan::new(None, 8_000, 0, true);
    for (offset, clear) in [(4_900, 100), (4_900, 99), (4_901, 99), (4_975, 25)] {
        let b = Plan::new(Some(&a), 100, offset, true);
        let mut scene = a.scene(3_000);
        let (input, stations) = scene.input_on(ORDINARY, 0, 29_500, 6_900);
        let vehicle = scene.world.spawn_vehicle(input).unwrap();
        scene.cars.push(Placed { vehicle, stations });
        let mut tx = begin(&mut scene, &b, clear).unwrap();
        for _ in 0..11 {
            scene.step();
        }
        assert!(scene.holds(0));
        let snap = scene.world.capture_snapshot().unwrap();
        assert_eq!(snap.time_ms, 1_100);
        tx.pump(&mut scene.world).unwrap();
        let result = tx.commit(&mut scene.world);
        if clear == DT {
            let _events = result.unwrap();
            let record = scene.world.state.clearance_windows(vehicle).unwrap();
            assert_eq!(record.tightest.unwrap().deadline_ms, snap.time_ms + DT);
            scene.step();
            assert!(!scene.holds(0));
        } else {
            assert!(matches!(result,
                Err(crate::CutoverError::PolicyInstall(InstallError::Clearance(ClearanceError::Deadline(owner)))) if owner == vehicle));
            assert_eq!(snap, scene.world.capture_snapshot().unwrap());
        }
    }
}

#[test]
fn simultaneous_deadline_failures_use_live_order_after_restore() {
    // 两个独立冲突区。两车同拍越门、同拍超期，且均持有可由快照恢复的窗口。
    let plan = Plan::build(None, 4_000, 4_900, true, |network| {
        network.roads.extend([
            ("u-in", -30., 0.),
            ("u-out", 0., 40.),
            ("v-in", -30., 0.),
            ("v-out", 0., 40.),
        ]);
        network.links.extend([("u-in", "u-out"), ("v-in", "v-out")]);
        network.paths.extend([
            Path {
                red: true,
                ..path("u-path", &["u-in", "u-out"], &[0])
            },
            Path {
                red: true,
                ..path("v-path", &["v-in", "v-out"], &[0])
            },
        ]);
        network.streams.extend([
            stream("u", "u-path", "far", ((1, 0.5), (1, 4.)), &["v"]),
            stream("v", "v-path", "far", ((1, 0.5), (1, 4.)), &[]),
        ]);
        network.streams[2].gap_profile = "ordinary-gap";
    });
    let mut scene = plan.scene(4_000);
    for route in [ORDINARY, &["v-in", "v-out"]] {
        scene.place((route, 0, 19_000, 10_000));
    }
    for _ in 0..11 {
        scene.step();
    }
    assert!(scene.holds(0) && scene.holds(1));
    let mut snap = scene.world.capture_snapshot().unwrap();
    snap.tick = 50;
    snap.time_ms = 5_000;
    let mut digest = None;
    let _lock = crate::kernel::execution::RESOURCE_TEST_LOCK.lock().unwrap();
    for reversed in [false, true] {
        if reversed {
            snap.vehicles.swap(0, 1);
        }
        for threads in [1, 2, 4] {
            let mut world = crate::restore_lfrs(
                &crate::encode_lfrs(&snap),
                scene.world.revision(),
                scene.world.profiles().profile_set().clone(),
                scene.world.committed_source().clone(),
                scene.world.config(),
                ExecutionConfig::new(std::num::NonZeroU32::new(threads).unwrap()),
                crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
            )
            .unwrap()
            .into_world();
            let current = world
                .direct_state_digest(crate::SnapshotDigestLimits::new(1 << 20))
                .unwrap();
            assert_eq!(digest.get_or_insert(current), &current);
            let first = world.state.committed.live_order[0];
            assert_eq!(first.index(), u32::from(reversed));
            let before = crate::encode_lfrs(&world.capture_snapshot().unwrap());
            for _ in 0..2 {
                assert_eq!(
                    world.step(TickInput::new(DT)).unwrap_err(),
                    crate::StepError::ClearanceDeadline(first)
                );
                assert_eq!(
                    before,
                    crate::encode_lfrs(&world.capture_snapshot().unwrap())
                );
            }
        }
    }
}
