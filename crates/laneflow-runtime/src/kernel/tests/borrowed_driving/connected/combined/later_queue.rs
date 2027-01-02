//! 已授予的横移遇到新队尾。队尾速度上限 1 mm/s，入场时静止。
//! 每拍比对捕获和直接摘要，避免清尾后恢复正常掩盖中间的非法提交。
use super::*;

pub(super) fn checked(w: &TrafficWorld) -> crate::CapturedSnapshot {
    w.state.check_borrowed_gaps().unwrap();
    let snapshot = w.capture_snapshot().unwrap();
    assert_eq!(
        w.direct_state_digest(crate::SnapshotDigestLimits::new(1 << 20))
            .unwrap(),
        crate::deterministic_state_digest(&snapshot).unwrap()
    );
    snapshot
}

struct Arrival {
    speed: u32,
    tick: u32,
    decel: f64,
    source_leader: bool,
}

impl Arrival {
    fn run(&self, t: &Trial, inbound: bool, rear: u32, accept: bool, replay: bool) {
        let (fleet, slow) = queued_fleet(self.decel);
        let mut w = install(t, fleet.clone(), 1);
        let target = queue_route(&mut w, t, inbound);
        if self.source_leader {
            let source = queue_route(&mut w, t, !inbound);
            spawn(&mut w, source, 1 - slow, 75_000, 11_000);
        }
        let request = crossing(
            &mut w,
            t,
            inbound,
            1 - slow,
            (25_000, self.speed, 25_000, 13.9),
        );
        let h = request.vehicle;
        w.step_with_route_handoffs(TickInput::new(STEP), &[request])
            .unwrap();
        checked(&w);
        for _ in 1..self.tick {
            w.step(TickInput::new(STEP)).unwrap();
            checked(&w);
        }
        assert!(w.vehicle_route_handoffs(h).next().is_some());
        let before = checked(&w);
        let result = w.spawn_vehicle(
            VehicleSpawnInput::new(
                VehicleProfileOrdinal::from_raw(slow),
                target,
                0,
                rear + 4_500,
                0,
            )
            .with_open_entrance(),
        );
        if !accept {
            if self.source_leader {
                assert!(
                    matches!(result, Err(crate::SpawnError::UnsafeFollower { follower }) if follower == h)
                );
            } else {
                assert_eq!(
                    result.unwrap_err(),
                    crate::SpawnError::StopConstraintUnsatisfiable
                );
            }
            assert_eq!(
                crate::encode_lfrs(&checked(&w)),
                crate::encode_lfrs(&before)
            );
            w.step(TickInput::new(STEP)).unwrap();
            checked(&w);
            return;
        }
        let lead = result.unwrap();
        let mut cold = None;
        let mut restored = [false; 2];
        for n in 0..=55 {
            let saved = checked(&w);
            if let Some(active) = w.state.committed.handoffs.first() {
                let side = usize::from(active.front_handed_off);
                if !self.source_leader {
                    // 同一目标边上必须始终覆盖至 56,614 mm。补段与车身相接。
                    let pieces = &active.protections;
                    let body = pieces.iter().find(|p| p.role == 2).unwrap();
                    let downstream = pieces.iter().find(|p| p.role == 4).unwrap();
                    assert_eq!(body.edge, downstream.edge);
                    assert!(body.end_mm >= downstream.start_mm);
                    assert_eq!(downstream.end_mm, 56_614);
                }
                // 原反查失败恰在插车后第 14 拍。另在交接两侧分别换工作线程数。
                if replay && (!restored[side] || n == 13) {
                    let mut setup = input(t, fleet.clone(), 3);
                    setup.config = demand::queue_config();
                    cold = Some(matrix::resume_input(
                        &saved,
                        revisions::handoff_input(setup),
                    ));
                    matrix::equal_state(&w, cold.as_ref().unwrap());
                    restored[side] = true;
                }
            }
            if n == 55 {
                break;
            }
            w.step(TickInput::new(STEP)).unwrap();
            if let Some(other) = &mut cold {
                other.step(TickInput::new(STEP)).unwrap();
                matrix::equal(&w, other);
            }
        }
        assert!(w.vehicle_route_handoffs(h).next().is_none());
        let car = w.vehicle(h).unwrap();
        assert_eq!(car.route_edge_index(), 1);
        assert!(w.vehicle(lead).unwrap().progress_mm() >= car.progress_mm() + 6_501);
        if replay {
            assert_eq!(restored, [true, true]);
            w.despawn_vehicle(lead).unwrap();
            for _ in 0..2_500 {
                w.step(TickInput::new(STEP)).unwrap();
                checked(&w);
                if w.vehicle(h).unwrap().status() == VehicleStatus::Completed {
                    return;
                }
            }
            panic!("队尾移走后未走完路线，初速 {}，车尾 {rear}", self.speed);
        }
    }
}

#[test]
fn a_new_source_tail_cannot_enter_a_temporary_dip_in_the_remaining_sweep() {
    let t = compile(&network());
    let (fleet, slow) = queued_fleet(4.5);
    let mut w = install(&t, fleet, 1);
    let route = queue_route(&mut w, &t, true);
    let a = crossing(&mut w, &t, false, 1 - slow, (29_000, 4_000, 20_000, 5.));
    let h = a.vehicle;
    w.step_with_route_handoffs(TickInput::new(STEP), &[a])
        .unwrap();
    let mut previous = None;
    let mut inserted = false;
    for tick in 1..=65 {
        let before = checked(&w);
        let source = w
            .state
            .committed
            .handoffs
            .first()
            .and_then(|active| active.protections.iter().find(|p| p.role == 1))
            .map(|p| (p.start_mm, p.end_mm));
        if let Some((start, end)) = source {
            if let Some((lo, hi)) = previous {
                assert!(
                    lo <= start && end <= hi,
                    "{tick}: {lo}..{hi} -> {start}..{end}"
                );
            } else {
                assert_eq!(tick, 1);
            }
            if tick == 7 {
                // 独立细分给出 40,961 mm，车尾 41,100 mm 放入后第九拍不能存档。
                let tail = |rear| {
                    VehicleSpawnInput::new(
                        VehicleProfileOrdinal::from_raw(slow),
                        route,
                        0,
                        rear + 4_500,
                        0,
                    )
                    .with_open_entrance()
                };
                assert!(end > 41_100);
                for rear in [41_100, end - 1] {
                    assert_eq!(
                        w.spawn_vehicle(tail(rear)),
                        Err(crate::SpawnError::StopConstraintUnsatisfiable)
                    );
                    assert_eq!(
                        crate::encode_lfrs(&checked(&w)),
                        crate::encode_lfrs(&before)
                    );
                }
                w.spawn_vehicle(tail(end)).unwrap();
                checked(&w);
                inserted = true;
            }
        }
        previous = source;
        w.step(TickInput::new(STEP)).unwrap();
    }
    checked(&w);
    assert!(inserted);
    assert!(w.vehicle_route_handoffs(h).next().is_none());
}

#[test]
fn a_late_queue_cannot_strand_an_admitted_travel_inverse() {
    let t = high_speed();
    let mut case = Arrival {
        speed: 9_500,
        tick: 9,
        decel: 2.0149,
        source_leader: true,
    };
    for rear in 64_245..=64_249 {
        case.run(&t, true, rear, rear != 64_245, rear == 64_246);
    }
    case.decel = 4.5;
    case.run(&t, true, 64_245, true, false);
}

#[test]
fn a_late_queue_can_touch_but_not_enter_the_fixed_end() {
    let t = high_speed();
    let mut case = Arrival {
        speed: 13_900,
        tick: 3,
        decel: 4.5,
        source_leader: false,
    };
    for rear in 56_610..=56_616 {
        case.run(&t, true, rear, rear >= 56_614, rear == 56_614);
    }
    case.speed = 12_345;
    for inbound in [true, false] {
        case.run(&t, inbound, 56_595, false, false);
        case.run(&t, inbound, 56_614, true, false);
    }
}

#[test]
fn projected_micrometres_survive_a_source_leader_and_a_new_target_leader() {
    let t = high_speed();
    let case = Arrival {
        speed: 10_000,
        tick: 5,
        decel: 2.0149,
        source_leader: true,
    };
    for rear in 60_138..=60_142 {
        case.run(&t, true, rear, rear != 60_138, rear == 60_139);
    }
}
