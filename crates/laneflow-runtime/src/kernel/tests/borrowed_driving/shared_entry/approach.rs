//! 以共用进口起点为独立基准，检查投放、每一拍和候选世界。
use super::*;
use crate::{ReplaceError, SpawnError};

fn fast() -> Junction {
    let mut j = opposing();
    j.roads[0].speed_mm_s = 13_900;
    j
}

fn at(route: RouteHandle, front: u32, speed: u32) -> VehicleSpawnInput {
    VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, front, speed)
        .with_open_entrance()
}

#[test]
fn either_spawn_order_refuses_the_first_unsafe_speed_and_allows_retry() {
    let t = compile(&fast());
    assert_eq!(&t.paths()[0].stations_mm[..3], &[-36_000, -6_000, 0]);
    for first in [0, 1] {
        for speed in [9_721, 10_000] {
            let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
            let r = register(&mut w, &t);
            let pair = [at(r[0], 29_000, 5_000), at(r[2], 19_500, speed)];
            let h = w.spawn_vehicle(pair[first]).unwrap();
            let before = w.capture_snapshot().unwrap();
            let cursor = w.event_cursor();
            let error = if first == 0 {
                SpawnError::UnsafeLeader { leader: h }
            } else {
                SpawnError::UnsafeFollower { follower: h }
            };
            assert_eq!(w.spawn_vehicle(pair[1 - first]), Err(error));
            assert_eq!(w.capture_snapshot().unwrap(), before);
            assert_eq!(w.event_cursor(), cursor);
            let retry = if first == 0 {
                at(r[2], 19_500, 9_720)
            } else {
                // 同一处换成直行前车，仍按普通摆放规则接纳。
                at(r[2], 29_000, 5_000)
            };
            w.spawn_vehicle(retry).unwrap();
            w.step(TickInput::new(STEP)).unwrap();
        }
    }
}

#[test]
fn stopping_before_the_entry_does_not_waive_the_ordinary_first_step_check() {
    let t = compile(&fast());
    let mut car = test_profiles::car("car", "motor");
    car.iidm.emergency_deceleration_meters_per_second_squared = 3.;
    let fleet = test_profiles::compile(MODULE, &[car]);
    // 到进口可停车，但首拍紧急制动仍需 854.4 mm，扣除最小间距只有 383 mm。
    // 预检须认出硬截断，不能因目标经浮点计算再向零取整成 382,999 µm 就放入。
    for path in [0, 2] {
        for first in [0, 1] {
            let mut w = TrafficWorld::install(input(&t, fleet.clone(), 1)).unwrap();
            let r = register(&mut w, &t);
            let pair = [at(r[path], 24_275, 4_428), at(r[2], 17_392, 8_694)];
            let h = w.spawn_vehicle(pair[first]).unwrap();
            let before = w.capture_snapshot().unwrap();
            let error = if first == 0 {
                SpawnError::UnsafeLeader { leader: h }
            } else {
                SpawnError::UnsafeFollower { follower: h }
            };
            assert_eq!(w.spawn_vehicle(pair[1 - first]), Err(error));
            assert_eq!(w.capture_snapshot().unwrap(), before);
        }
    }
}

#[test]
fn replacing_a_completed_vehicle_cannot_introduce_either_unsafe_neighbor() {
    let t = compile(&fast());
    for first in [0, 1] {
        let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
        let r = register(&mut w, &t);
        let done = spawn(&mut w, r[2], 0, 20_000, 5_000);
        for _ in 0..500 {
            w.step(TickInput::new(STEP)).unwrap();
            if w.vehicle(done).unwrap().status() == VehicleStatus::Completed {
                break;
            }
        }
        assert_eq!(w.vehicle(done).unwrap().status(), VehicleStatus::Completed);
        let pair = [at(r[0], 29_000, 5_000), at(r[2], 19_500, 10_000)];
        let h = w.spawn_vehicle(pair[first]).unwrap();
        let before = w.capture_snapshot().unwrap();
        let cursor = w.event_cursor();
        let error = if first == 0 {
            ReplaceError::UnsafeLeader { leader: h }
        } else {
            ReplaceError::UnsafeFollower { follower: h }
        };
        assert_eq!(
            w.replace_completed_vehicle(done, pair[1 - first]),
            Err(error)
        );
        assert_eq!(w.capture_snapshot().unwrap(), before);
        assert_eq!(w.event_cursor(), cursor);
        w.replace_completed_vehicle(
            done,
            [at(r[2], 29_000, 5_000), at(r[2], 19_500, 9_720)][1 - first],
        )
        .unwrap();
        w.step(TickInput::new(STEP)).unwrap();
    }
}

#[test]
fn the_braking_envelope_survives_rounding_and_a_masked_leader() {
    let t = compile(&fast());
    let asset = published(&t);
    for (b, dt, x, speed, masked) in [
        (4.5, 100, 19_500, 9_720, false),
        (4.5, 33, 21_933, 8_520, false),
        (4.501, 100, 20_387, 9_302, false),
        (3.015, 16, 20_670, 7_500, false),
        (4.5, 33, 18_354, 10_237, true),
        (3.015, 16, 19_313, 8_027, true),
    ] {
        let mut car = test_profiles::car("car", "motor");
        car.iidm.emergency_deceleration_meters_per_second_squared = b;
        let fleet = test_profiles::compile(MODULE, &[car]);
        let setup = |workers| {
            published_input(asset.revision().clone(), fleet.clone(), workers, dt)
                .with_borrowed_network(&asset)
                .unwrap()
        };
        let mut w = TrafficWorld::install(setup(1)).unwrap();
        let r = register(&mut w, &t);
        let lead = w
            .spawn_vehicle(boundaries::at(
                &t.paths()[0],
                r[0],
                if masked { -3_000 } else { -7_000 },
                5_000,
            ))
            .unwrap();
        let middle = masked.then(|| spawn(&mut w, r[2], 0, 26_000, 4_600));
        let follow = spawn(&mut w, r[2], 0, x, speed);
        let mut resumed: Option<TrafficWorld> = None;
        let mut entered = false;
        for tick in 1..=3000 {
            let rear = front(&t, 0, w.vehicle(lead).unwrap()) - 4_500;
            w.step(TickInput::new(dt)).unwrap();
            if let Some(cold) = &mut resumed {
                cold.step(TickInput::new(dt)).unwrap();
                matrix::equal(&w, cold);
            }
            let f = w.vehicle(follow).unwrap();
            let head = front(&t, 2, f) * 1_000 + i64::from(f.carry_um());
            if rear <= 0 {
                // 独立算停车界，用前车拍初的车尾，不预支它本拍前进的距离。
                let speed = f64::from(f.speed_mm_s());
                let stop = (speed * speed / (2. * f64::from(b as f32))).ceil() as i64;
                let gap = rear * 1_000 - head;
                let upstream = head < -6_000_000 && stop <= (-6_001_000 - head).max(0);
                let behind = gap >= 1_000 && stop <= (gap - 2_001_000).max(0);
                assert!(
                    upstream || behind,
                    "step={dt} b={b} tick={tick} head={head} stop={stop} rear={rear}"
                );
            }
            if tick == 2 {
                if let Some(other) = middle {
                    w.despawn_vehicle(other).unwrap();
                }
                resumed = Some(matrix::resume_input(
                    &w.capture_snapshot().unwrap(),
                    setup(3),
                ));
            }
            entered |= head >= -6_000_000;
            if [lead, follow]
                .iter()
                .all(|&h| w.vehicle(h).unwrap().status() == VehicleStatus::Completed)
            {
                break;
            }
            assert_ne!(tick, 3000);
        }
        assert!(entered);
    }
}

#[test]
fn an_immobile_leader_never_lends_the_follower_its_next_displacement() {
    let t = compile(&fast());
    let mut queue = test_profiles::car("queue", "motor");
    queue.iidm.desired_speed_meters_per_second = 0.001;
    let fleet = test_profiles::compile(MODULE, &[test_profiles::car("car", "motor"), queue]);
    let slow = fleet
        .profiles()
        .iter()
        .position(|p| p.desired_speed_mm_s() == 1)
        .unwrap() as u32;
    let mut w = TrafficWorld::install(input(&t, fleet, 1)).unwrap();
    let r = register(&mut w, &t);
    let block = w
        .spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(slow), r[0], 1, 5_000, 0)
                .with_open_entrance(),
        )
        .unwrap();
    let lead = spawn(&mut w, r[0], 1 - slow, 29_000, 0);
    let follow = spawn(&mut w, r[2], 1 - slow, 19_500, 9_720);
    for _ in 0..35 {
        w.step(TickInput::new(STEP)).unwrap();
        let a = w.vehicle(lead).unwrap();
        let b = w.vehicle(follow).unwrap();
        assert_eq!(
            (a.progress_mm(), a.carry_um(), a.speed_mm_s()),
            (29_000, 0, 0)
        );
        assert!(front(&t, 2, b) <= -11_500);
        w.capture_snapshot().unwrap();
    }
    assert_eq!(w.vehicle(follow).unwrap().speed_mm_s(), 0);
    w.despawn_vehicle(block).unwrap();
    for _ in 0..600 {
        w.step(TickInput::new(STEP)).unwrap();
        if [lead, follow]
            .iter()
            .all(|&h| w.vehicle(h).unwrap().status() == VehicleStatus::Completed)
        {
            return;
        }
    }
    panic!("queue did not drain after release");
}

#[test]
fn a_revision_and_cold_start_preserve_an_approach_with_carry() {
    let mut j = fast();
    let a = compile(&j);
    j.gaps_ms[0] += 100;
    let b = compile(&j);
    let mut w = TrafficWorld::install(input(&a, profiles(), 1)).unwrap();
    let r = register(&mut w, &a);
    spawn(&mut w, r[0], 0, 29_000, 5_000);
    let h = spawn(&mut w, r[2], 0, 19_500, 9_720);
    let mut tx =
        revisions::prepare_input(&mut w, input(&b, profiles(), 1), &b.diff_from(&a).unwrap())
            .unwrap();
    w.step(TickInput::new(STEP)).unwrap();
    let before = w.vehicle(h).unwrap();
    assert_ne!(before.carry_um(), 0);
    tx.pump(&mut w).unwrap();
    let _events = tx.commit(&mut w).unwrap();
    let car = w.vehicle(w.state.committed.live_order[1]).unwrap();
    assert_eq!(
        (car.progress_mm(), car.speed_mm_s(), car.carry_um()),
        (before.progress_mm(), before.speed_mm_s(), before.carry_um())
    );
    let mut cold = matrix::resume(&b, &w.capture_snapshot().unwrap());
    for _ in 0..600 {
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        matrix::equal(&w, &cold);
        if w.state
            .committed
            .live_order
            .iter()
            .all(|&h| w.vehicle(h).unwrap().status() == VehicleStatus::Completed)
        {
            return;
        }
    }
    panic!("both cars must finish after cutover");
}

#[test]
fn an_extra_micrometre_invalidates_a_cold_start_before_the_entry() {
    let t = compile(&fast());
    let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
    let r = register(&mut w, &t);
    spawn(&mut w, r[0], 0, 29_000, 5_000);
    spawn(&mut w, r[2], 0, 19_501, 9_720);
    let mut saved = w.capture_snapshot().unwrap();
    let restore = |s: &crate::CapturedSnapshot| {
        let x = input(&t, profiles(), 3);
        crate::restore_lfrs(
            &crate::encode_lfrs(s),
            x.revision,
            x.profiles,
            x.source,
            x.config,
            x.execution,
            crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
        )
    };
    // 9.72² / 9 = 10.4976 m。给进口留 1 mm 后恰余 400 µm。
    let i = saved
        .vehicles
        .iter()
        .position(|v| v.progress_mm == 19_501)
        .unwrap();
    saved.vehicles[i].carry_um = 400;
    let mut cold = restore(&saved).unwrap().into_world();
    cold.step(TickInput::new(STEP)).unwrap();
    saved.vehicles[i].carry_um = 401;
    assert!(matches!(
        restore(&saved),
        Err(crate::SnapshotRestoreError::Vehicle {
            error: SpawnError::VehicleDesign(crate::VehicleDesignError::BorrowedGap {
                gap_mm: 4_999,
                carry_um: 401,
                ..
            }),
            ..
        })
    ));
}
