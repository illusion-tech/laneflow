use super::{Scene, restore};
use crate::snapshot_wire as wire;
use laneflow_runtime::{
    SnapshotRestoreError, SnapshotRestoreLimits, TickInput, encode_lfrs, restore_lfrs,
};
use std::num::NonZeroU32;

#[test]
fn reserved_motion_inverts_the_whole_curve_under_the_grant_budget() {
    use laneflow_static_network::vehicle::{AxleDimensions, Failure, HandoffQuery};
    let mut scene = Scene::new(1);
    let change = scene.changer(0, "car", 83_750, 10_000);
    let request = scene.request(&change);
    let binding = change.binding.boundary_at(request.source_index).unwrap();
    let query = HandoffQuery {
        revision: binding.revision(),
        frame: binding.frame(),
        corridor: binding.corridor(),
        station_window_mm: request.station_window_mm,
        rear_stations_mm: [80_000, 105_000],
        axles: AxleDimensions {
            wheelbase_m: 2.65,
            half_track_m: 0.8,
            reference_height_m: 0.55,
        },
    };
    let network = scene.world.revision();
    let grant = |budget| network.handoff_reservation_length(&query, binding.window(), 1, budget);
    let proof = grant(request.limits.tracks);
    let distance = proof.bounds.unwrap().distance;
    assert!(proof.work <= 4_096);
    assert_eq!(grant(proof.work), proof);
    let short = grant(proof.work - 1);
    assert_eq!(short.bounds, Err(Failure::WorkLimit));
    assert_eq!(short.work, proof.work - 1);

    let inverse = |um: u64| {
        let report = network.reserved_handoff_travel_after_motion(
            &query,
            binding.window(),
            um / 1000,
            (um % 1000) as u16,
            1,
            proof.work,
        );
        assert!(report.work <= proof.work);
        let range = report.bounds.unwrap().rear.millimetres();
        assert!(range[1] - range[0] <= 2);
        range
    };
    // 平面直线，横移 3.5 m。独立积五次横移导数的模，再以固定步进的微米精度反查。
    let rate = |u: f64| {
        let product = u * (1. - u);
        libm::hypot(25_000., 3_500. * 30. * product * product)
    };
    for i in 0..=127 {
        let t = f64::from(i) / 127.;
        let h = t / 256.;
        let mm = (0..256)
            .map(|j| {
                let u = f64::from(j) * h;
                h * (rate(u) + 4. * rate(u + h / 2.) + rate(u + h)) / 6.
            })
            .sum::<f64>();
        let [lo, hi] = inverse((mm * 1000.).round() as u64);
        let expected = 80_000. + 25_000. * t;
        assert!(
            (lo as f64..=hi as f64).contains(&expected),
            "{i}: {lo}..={hi}"
        );
    }
    let (whole, fraction) = distance.clearance_motion();
    let end = whole * 1000 + u64::from(fraction);
    assert_eq!(inverse(end - 1)[1], 105_000);
    assert_eq!(inverse(end + 1), [105_000; 2]);
}

#[test]
fn four_millisecond_handoff_remains_located_until_release_and_replays_at_tick_640() {
    let tick = TickInput::new(4);
    let mut scene = Scene::at_interval(1, 4);
    let change = scene.changer(0, "car", 44_000, 10_000);
    let request = scene.request(&change);
    let trial = scene.trial(&change, &request);
    let preview = scene
        .world
        .preview_route_handoff_at(&change.binding, request.source_index, &trial)
        .unwrap();
    let query = |work| {
        preview
            .travel(
                laneflow_runtime::RouteHandoffTravelTarget::DistanceMm(25_600),
                NonZeroU32::MIN,
                work,
            )
            .unwrap()
    };
    let located = query(request.limits.tracks);
    let bounds = located.bounds.unwrap().rear.millimetres();
    // 独立弧长积分给出起点后 25.312821 m。两端向外取整到毫米。
    assert!(
        bounds[0] <= request.rear_stations_mm[0] + 25_312
            && bounds[1] >= request.rear_stations_mm[0] + 25_313
    );
    assert!(bounds[1] - bounds[0] <= 2);
    assert_eq!(query(located.work), located);
    let short = query(located.work - 1);
    assert_eq!(short.work, located.work - 1);
    assert_eq!(
        short.bounds,
        Err(laneflow_static_network::vehicle::Failure::WorkLimit)
    );
    scene
        .world
        .step_with_route_handoffs(tick, &[request])
        .unwrap();
    for i in 2..=639 {
        scene
            .world
            .step(tick)
            .unwrap_or_else(|e| panic!("tick {i}: {e}"));
    }
    assert_eq!(
        scene
            .world
            .vehicle_route_handoffs(change.vehicle)
            .next()
            .unwrap()
            .rear_travel_mm,
        25_560
    );
    let mut replay = restore(&scene, NonZeroU32::new(3).unwrap());
    for i in 640..=760 {
        scene
            .world
            .step(tick)
            .unwrap_or_else(|e| panic!("tick {i}: {e}"));
        replay.step(tick).unwrap();
        assert_eq!(
            scene.world.vehicle(change.vehicle),
            replay.vehicle(change.vehicle)
        );
        if i == 640 {
            assert_eq!(
                scene
                    .world
                    .vehicle_route_handoffs(change.vehicle)
                    .next()
                    .unwrap()
                    .rear_travel_mm,
                25_600
            );
        }
        if !scene.held(change.vehicle) {
            assert_eq!(i, 758);
            assert!(
                replay
                    .vehicle_route_handoffs(change.vehicle)
                    .next()
                    .is_none()
            );
            return;
        }
    }
    panic!("车尾未清空");
}

#[test]
fn fast_terminal_tick_finishes_with_the_whole_continuation_and_replays() {
    let tick = TickInput::new(1000);
    let mut scene = Scene::at_interval(1, 1000);
    let change = scene.changer(0, "car", 83_750, 10_000);
    let request = scene.request(&change);
    scene
        .world
        .step_with_route_handoffs(tick, &[request])
        .unwrap();
    for _ in 2..=3 {
        scene.world.step(tick).unwrap();
    }
    let active = scene
        .world
        .vehicle_route_handoffs(change.vehicle)
        .next()
        .unwrap();
    assert_eq!(active.rear_travel_mm, 30_000);
    let before = scene.front(change.vehicle);
    let mut replay = restore(&scene, NonZeroU32::new(3).unwrap());
    let mut shortened = encode_lfrs(&scene.world.capture_snapshot().unwrap());
    let root = wire::size_prefixed_root_as_runtime_snapshot(&shortened).unwrap();
    let held = root.vehicles().get(0).handoffs().get(0);
    let row = held
        .protections()
        .iter()
        .find(|p| p.role() == wire::HandoffProtectionRole::Downstream)
        .unwrap();
    // 完整目标扫过止于 113,869 mm。第三拍的剩余段已缩短，补段不抵扣
    // 10 m 普通续行和 2.5 m 间距。车身保护到下游保护之间不得留下空隙。
    let anchor = 113_869 - super::CUT;
    let body_end = held
        .protections()
        .iter()
        .find(|p| p.role() == wire::HandoffProtectionRole::Target)
        .unwrap()
        .end_mm();
    assert!(row.start_mm() < anchor && row.start_mm() < body_end);
    assert_eq!(row.end_mm(), anchor + 12_500);
    let offset = row.0.as_ptr().addr() - shortened.as_ptr().addr();
    let mut old = *row;
    old.set_end_mm(old.start_mm() + 7_000);
    shortened[offset..offset + old.0.len()].copy_from_slice(&old.0);
    assert_eq!(
        restore_lfrs(
            &shortened,
            scene.world.revision(),
            scene.world.profiles().profile_set().clone(),
            scene.world.committed_source().clone(),
            scene.world.config(),
            scene.world.execution_config(),
            SnapshotRestoreLimits::new(4 << 20, 4096)
        )
        .unwrap_err(),
        SnapshotRestoreError::InvalidHandoffState
    );
    scene.world.step(tick).unwrap();
    assert!(!scene.held(change.vehicle));
    // 曲线末端仅余约 0.29 m，已接近直行；完整的第四拍必须在目标车道走足 10 m。
    assert_eq!(
        scene.world.vehicle(change.vehicle).unwrap().speed_mm_s(),
        10_000
    );
    assert!(scene.front(change.vehicle).abs_diff(before + 10_000) <= 1);
    replay.step(tick).unwrap();
    assert_eq!(
        scene.world.vehicle(change.vehicle),
        replay.vehicle(change.vehicle)
    );
}

#[test]
fn fast_terminal_tick_waits_for_the_occupied_additional_exit_space() {
    let mut scene = Scene::at_interval(1, 1000);
    let change = scene.changer(0, "car", 83_750, 10_000);
    let request = scene.request(&change);
    let exit = super::CUT
        + scene.approaches(&change, &request).swept_sides[1]
            .as_ref()
            .unwrap()
            .addresses()
            .last()
            .unwrap()
            .progress_mm[1];
    // 前车车尾位于旧的 7 m 保护范围以外，但会被速度为 10 m/s 的末拍触及。
    let leader = scene.straight(1, exit + 9_000 + 4_500, 0);
    let tick = TickInput::new(1000);
    scene
        .world
        .step_with_route_handoffs(tick, &[request])
        .unwrap();
    assert!(!scene.held(change.vehicle));
    assert!(scene.front(leader) >= exit + 13_500);
}

#[test]
fn selected_handoff_brakes_for_its_target_route_end_before_front_transfer() {
    let tick = TickInput::new(1_000);
    let mut scene = Scene::fast_finite_target();
    let change = scene.changer(0, "car", 83_750, 30_000);
    let through = scene.straight(2, 20_000, 1_000);
    let mut request = scene.request(&change);
    request.rear_stations_mm = [80_000, 155_000];
    request.speed_m_s = 30.;
    scene
        .world
        .step_with_route_handoffs(tick, &[request])
        .unwrap();
    assert!(scene.held(change.vehicle));
    let first = scene.world.vehicle(change.vehicle).unwrap();
    assert_eq!(first.route_edge_index(), 1);
    let mut speed_at_transfer = None;
    let mut replay = restore(&scene, NonZeroU32::new(3).unwrap());
    for i in 2..=24 {
        scene
            .world
            .step(tick)
            .unwrap_or_else(|e| panic!("tick {i}: {e}"));
        replay.step(tick).unwrap();
        let state = scene.world.vehicle(change.vehicle).unwrap();
        assert_eq!(scene.world.live_vehicles(), &[change.vehicle, through]);
        assert_eq!(
            scene.world.committed_pose_sources().count(),
            if state.status() == laneflow_runtime::VehicleStatus::Completed {
                1
            } else {
                2
            },
        );
        if scene.held(change.vehicle)
            && state.route_edge_index() == 2
            && speed_at_transfer.is_none()
        {
            speed_at_transfer = Some(state.speed_mm_s());
        }
        assert_eq!(Some(state), replay.vehicle(change.vehicle));
        assert_eq!(
            encode_lfrs(&scene.world.capture_snapshot().unwrap()),
            encode_lfrs(&replay.capture_snapshot().unwrap()),
        );
        if state.status() == laneflow_runtime::VehicleStatus::Completed {
            assert!(
                (first.speed_mm_s() - 9_000..first.speed_mm_s())
                    .contains(&speed_at_transfer.unwrap())
            );
            assert_eq!(state.route_edge_index(), 2);
            assert_eq!(scene.front(change.vehicle), 166_131);
            assert_eq!(state.speed_mm_s(), 0);
            assert!(!scene.held(change.vehicle));
            scene.world.step(tick).unwrap();
            assert_eq!(scene.world.vehicle(change.vehicle), Some(state));
            assert_eq!(scene.world.committed_pose_sources().count(), 1);
            return;
        }
    }
    panic!("车辆未在目标车道的路线终点完成");
}

#[test]
fn unrelated_completion_preserves_the_later_active_handoff_row() {
    let mut scene = Scene::new(1);
    let through = scene.straight(2, 349_000, 500);
    let change = scene.changer(0, "car", 83_750, 10_000);
    let request = scene.request(&change);
    let tick = TickInput::new(100);
    scene
        .world
        .step_with_route_handoffs(tick, &[request])
        .unwrap();
    assert!(scene.held(change.vehicle));
    let mut replay = restore(&scene, NonZeroU32::new(3).unwrap());
    let mut completed_during_handoff = false;
    for _ in 2..=60 {
        scene.world.step(tick).unwrap();
        replay.step(tick).unwrap();
        assert_eq!(scene.world.live_vehicles(), &[through, change.vehicle]);
        assert_eq!(
            encode_lfrs(&scene.world.capture_snapshot().unwrap()),
            encode_lfrs(&replay.capture_snapshot().unwrap()),
        );
        let state = scene.world.vehicle(change.vehicle).unwrap();
        if scene.world.vehicle(through).unwrap().status()
            == laneflow_runtime::VehicleStatus::Completed
        {
            assert_eq!(scene.world.committed_pose_sources().count(), 1);
            assert!(
                scene
                    .world
                    .committed_pose_source(change.vehicle)
                    .unwrap()
                    .is_some()
            );
            completed_during_handoff |= scene.held(change.vehicle);
        }
        if !scene.held(change.vehicle) {
            assert!(completed_during_handoff);
            assert_eq!(state.route_edge_index(), 2);
            return;
        }
    }
    panic!("另一辆车完成后换道未能清尾");
}

#[test]
fn fast_terminal_tick_stops_at_the_route_end_or_the_next_registered_handoff() {
    let tick = TickInput::new(1000);
    for returns in [false, true] {
        let mut scene = Scene::at_interval(1, 1000);
        let change = scene.changer_on(0, "car", 310_500, 10_000, returns);
        let request = scene.request(&change);
        scene
            .world
            .step_with_route_handoffs(tick, &[request])
            .unwrap();
        assert!(scene.held(change.vehicle));
        for i in 2..=20 {
            scene
                .world
                .step(tick)
                .unwrap_or_else(|e| panic!("tick {i}, returns {returns}: {e}"));
            assert!(
                scene
                    .world
                    .vehicle(change.vehicle)
                    .unwrap()
                    .route_edge_index()
                    <= 2
            );
        }
        assert!(!scene.held(change.vehicle));
        let final_state = scene.world.vehicle(change.vehicle).unwrap();
        assert_eq!(final_state.route_edge_index(), 2);
        assert_eq!(final_state.speed_mm_s(), 0);
        assert_eq!(scene.front(change.vehicle), 350_000);
        assert_eq!(
            final_state.status() == laneflow_runtime::VehicleStatus::Completed,
            !returns
        );
    }
}
