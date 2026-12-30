//! 控制下游占用和生命周期命令，不修改已提交状态、裁决或时钟。
use super::*;
use crate::{ClearanceError, SpawnError};
use boundaries::at;

#[path = "commands/before_exit.rs"]
mod before_exit;
#[path = "commands/long_exit.rs"]
mod long_exit;
#[path = "commands/merge.rs"]
mod merge;
#[path = "commands/rejoin.rs"]
mod rejoin;
#[path = "commands/split.rs"]
mod split;
#[path = "commands/terminal_stop.rs"]
mod terminal_stop;

const LENGTH: i64 = 4_500;
const GAP: i64 = 2_000;

fn crossing() -> Junction {
    let mut j = junction();
    for r in &mut j.roads[2..] {
        r.boundary_mm[0] = -30_000;
    }
    j.roads[3].boundary_mm[1] = 1_000;
    j
}

fn terminal_junction(room: i64) -> Junction {
    let mut j = crossing();
    // 改动终点也会改变离散弦和最后接触点。只用最后一次读回的站位计算配时。
    let mut base = compile(&j);
    for _ in 0..12 {
        let mut stable = true;
        for (p, m) in base.paths().iter().zip(&j.paths) {
            assert!(p.clear_mm > p.exit_mm);
            let r = &mut j.roads[m.exit];
            let length = (i64::from(r.outside_mm) + p.clear_mm + LENGTH + room
                - p.stations_mm.last().unwrap())
            .try_into()
            .unwrap();
            stable &= r.outside_mm == length;
            r.outside_mm = length;
        }
        if stable {
            break;
        }
        base = compile(&j);
    }
    for p in base.paths() {
        assert_eq!(*p.stations_mm.last().unwrap() - p.clear_mm - LENGTH, room);
    }
    j.signal = Some(conservative_signal(&base));
    j
}

fn conservative_signal(base: &Trial) -> turn::Signal {
    let mut s = matrix::signal();
    s.controllers[0].phases_ms = [100, 100, 0];
    for (p, c) in base.paths().iter().zip(&mut s.clearance) {
        let target = p.clear_mm + LENGTH;
        let end = *p.stations_mm.last().unwrap();
        c.distance_mm = (p.clear_mm + i64::from(p.max_length_mm))
            .try_into()
            .unwrap();
        c.lost_steps = (2 * end + target + 200_000).try_into().unwrap();
        c.progress_mm = 1;
        c.entry_ms = 100;
        c.clear_ms = 100 * (c.distance_mm + c.lost_steps);
        s.controllers[0].phases_ms[2] = s.controllers[0].phases_ms[2].max(c.clear_ms);
    }
    s
}

#[test]
fn the_terminal_proof_checks_both_storage_bounds_and_the_last_lost_step() {
    for room in [7_501, 7_502, 8_999, 9_000] {
        let t = compile(&terminal_junction(room));
        let result = audited(input(&t, profiles(), 1));
        eprintln!("terminal storage={room} admitted={}", result.is_ok());
        if (7_502..9_000).contains(&room) {
            result.unwrap();
        } else {
            assert!(matches!(result,Err(ClearanceError::Downstream{
                available_mm, minimum_mm:7_502, exclusive_mm:9_000,..
            }) if available_mm==room as u64));
        }
    }
    for i in 0..2 {
        let mut j = terminal_junction(8_500);
        let c = &mut j.signal.as_mut().unwrap().clearance[i];
        c.lost_steps -= 1;
        c.clear_ms -= 100;
        assert!(matches!(
            audited(input(&compile(&j), profiles(), 1)),
            Err(ClearanceError::Missing { .. })
        ));
    }
}

fn owner(w: &TrafficWorld) -> VehicleHandle {
    w.state.committed.live_order[0]
}

#[test]
fn restoring_an_idle_short_vehicle_and_replacing_the_road_both_recheck_the_bound() {
    let mut j = terminal_junction(8_500);
    j.signal.as_mut().unwrap().controllers[0].phases_ms[0] = 10_000;
    let t = compile(&j);
    let mut w = audited(input(&t, profiles(), 1)).unwrap();
    let r = register(&mut w, &t)[0];
    let h = spawn(&mut w, r, 0, 36_000, 0);
    w.step(TickInput::new(STEP)).unwrap();
    let deadline = w.state.clearance_windows(h).unwrap().original.deadline_ms;
    let before = w.capture_snapshot().unwrap();
    let events = w.latest_transition_events().to_vec();
    let binding = w.world_binding();
    let mut short = test_profiles::car("short", "motor");
    short.iidm.length_meters = 4.2;
    let set = test_profiles::compile(MODULE, &[short, test_profiles::car("car", "motor")]);
    let target = input(&t, set, 3);
    assert!(matches!(
        crate::restore_lfrs(
            &crate::encode_lfrs(&before),
            target.revision,
            target.profiles,
            target.source,
            target.config,
            target.execution,
            crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12)
        )
        .unwrap()
        .into_world()
        .verify_clearance_timing(),
        Err(ClearanceError::Downstream {
            exclusive_mm: 8_400,
            ..
        })
    ));
    let wide = compile(&terminal_junction(9_000));
    assert!(matches!(
        audited(input(&wide, profiles(), 1)),
        Err(ClearanceError::Downstream {
            available_mm: 9_000,
            ..
        })
    ));
    // 改动在途路线的出口几何仍须保留原保护。时间验证与接管的拒绝原因相互独立。
    assert!(matches!(
        revisions::prepare_input(
            &mut w,
            input(&wide, profiles(), 1),
            &wide.diff_from(&t).unwrap()
        ),
        Err(crate::CutoverError::ConflictRevalidationFailed)
    ));
    assert_eq!(before, w.capture_snapshot().unwrap());
    assert_eq!(binding, w.world_binding());
    assert_eq!(events, w.latest_transition_events());
    j.signal.as_mut().unwrap().controllers[0].phases_ms[0] = 12_000;
    let next = compile(&j);
    let mut tx = revisions::prepare_input(
        &mut w,
        input(&next, profiles(), 1),
        &next.diff_from(&t).unwrap(),
    )
    .unwrap();
    w.step(TickInput::new(STEP)).unwrap();
    tx.pump(&mut w).unwrap();
    let _events = tx.commit(&mut w).unwrap();
    let windows = w.state.clearance_windows(h).unwrap();
    assert_eq!(
        windows.tightest.unwrap_or(windows.original).deadline_ms,
        deadline
    );
    let mut cold =
        matrix::resume_input(&w.capture_snapshot().unwrap(), input(&next, profiles(), 3));
    for _ in 0..300 {
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        matrix::equal(&w, &cold);
        if w.vehicle(h).unwrap().status() == VehicleStatus::Completed {
            assert!(w.state.clearance_windows(h).is_none());
            return;
        }
    }
    panic!("committed replacement did not drain");
}

#[test]
fn restore_checks_the_shortest_new_entrant_even_before_it_drives() {
    let t = compile(&terminal_junction(8_500));
    let start = |fleet: test_profiles::Profiles| {
        let car = fleet
            .profiles()
            .iter()
            .position(|v| v.length_mm() == 4_500)
            .unwrap();
        let mut w = audited(input(&t, fleet, 1)).unwrap();
        let r = register(&mut w, &t)[0];
        let h = spawn(&mut w, r, car as u32, 36_000, 0);
        w.step(TickInput::new(STEP)).unwrap();
        assert!(w.conflict_reservation(h).is_some());
        w
    };
    let original = start(profiles());
    let snapshot = original.capture_snapshot().unwrap();
    let bytes = crate::encode_lfrs(&snapshot);
    let restore = |next: WorldInstallInput| {
        crate::restore_lfrs(
            &bytes,
            next.revision,
            next.profiles,
            next.source,
            next.config,
            next.execution,
            crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
        )
    };
    let expanded = |length| {
        let mut short = test_profiles::car("short", "motor");
        short.iidm.length_meters = length;
        test_profiles::compile(MODULE, &[short, test_profiles::car("car", "motor")])
    };
    // 清空点距终点 13 m。已有车的下游仍放不下两辆短车，但短车自己越门时也须满足。
    assert!(matches!(
        restore(input(&t, expanded(4.333), 3))
            .unwrap()
            .into_world()
            .verify_clearance_timing(),
        Err(ClearanceError::Downstream {
            available_mm: 8_667,
            exclusive_mm: 8_666,
            ..
        })
    ));
    let set = expanded(4.334);
    let mut stale = input(&t, profiles(), 3);
    stale.profiles = set.clone();
    assert!(matches!(
        restore(stale)
            .unwrap()
            .into_world()
            .verify_clearance_timing(),
        Err(ClearanceError::Missing { .. })
    ));
    assert_eq!(original.capture_snapshot().unwrap(), snapshot);
    let mut cold = restore(input(&t, set.clone(), 3)).unwrap().into_world();
    assert_ne!(cold.profile_set_id(), snapshot.profile_set_id());
    // 以一开始就装有新车型集的连续世界对照。旧车型集与新车型集的身份本就不同。
    let mut reference = start(set);
    assert!(cold.latest_conflict_decisions().is_empty());
    assert!(cold.latest_transition_events().is_empty());
    matrix::equal_state(&reference, &cold);
    let h = owner(&reference);
    for tick in 2..=500 {
        reference.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        matrix::equal(&reference, &cold);
        if reference.vehicle(h).unwrap().status() == VehicleStatus::Completed {
            assert!(
                cold.state
                    .conflict_read()
                    .committed_reservations()
                    .is_empty()
            );
            assert!(cold.state.conflict_read().duties().is_empty());
            eprintln!("extra profile 4333=reject 4334=ok completed={tick}");
            return;
        }
    }
    panic!("restored holder did not drain");
}

#[test]
fn two_proven_length_ranges_give_identical_commits_and_releases() {
    let t = compile(&terminal_junction(8_500));
    let ranged = |limits| trial_input(&t, profiles(), 3, STEP, Some(limits));
    // 两份依据都须覆盖实际 4.5 m 车型。放宽到 4.25 m 就无法排除两辆前车。
    for limits in [[4_501, 4_700], [4_300, 4_499]] {
        assert!(matches!(
            audited(ranged(limits)),
            Err(ClearanceError::Missing { .. })
        ));
    }
    assert!(matches!(
        audited(ranged([4_250, 4_700])),
        Err(ClearanceError::Downstream {
            exclusive_mm: 8_500,
            ..
        })
    ));
    let mut slow = test_profiles::car("long-headway", "motor");
    slow.iidm.time_headway_seconds = 3.01;
    let fleet = test_profiles::compile(MODULE, &[slow, test_profiles::car("car", "motor")]);
    assert!(matches!(
        audited(input(&t, fleet, 1)),
        Err(ClearanceError::Missing { .. })
    ));

    for i in [0, 1] {
        let p = &t.paths()[i];
        let mut w = audited(input(&t, profiles(), 1)).unwrap();
        let route = register(&mut w, &t)[i];
        let h = spawn(&mut w, route, 0, 36_000, 0);
        let lead = w
            .spawn_vehicle(at(p, route, p.clear_mm + LENGTH * 2 + GAP + 2, 0))
            .unwrap();
        let wide = || ranged([4_300, 4_700]);
        let mut other = matrix::resume_input(&w.capture_snapshot().unwrap(), wide());
        other.verify_clearance_timing().unwrap();
        let mut release = None;
        for tick in 1..=600 {
            w.step(TickInput::new(STEP)).unwrap();
            other.step(TickInput::new(STEP)).unwrap();
            let saved = matrix::equal(&w, &other);
            if tick == 1 {
                assert!(w.conflict_reservation(h).is_some());
                other = matrix::resume_input(&saved, wide());
            }
            if w.conflict_reservation(h).is_none() {
                release.get_or_insert(tick);
            }
            if [h, lead]
                .iter()
                .all(|&v| w.vehicle(v).unwrap().status() == VehicleStatus::Completed)
            {
                assert!(w.state.conflict_read().duties().is_empty());
                assert!(w.state.conflict_read().committed_reservations().is_empty());
                eprintln!(
                    "two proofs path={i} release={} completed={tick}",
                    release.unwrap()
                );
                break;
            }
        }
        assert!(
            [h, lead]
                .iter()
                .all(|&v| w.vehicle(v).unwrap().status() == VehicleStatus::Completed)
        );
    }
}

fn replace_last(w: &mut TrafficWorld, p: &turn::PathProof, position: i64) {
    let tail = *w.state.committed.live_order.last().unwrap();
    let route = w.vehicle(tail).unwrap().route();
    w.despawn_vehicle(tail).unwrap();
    w.spawn_vehicle(at(p, route, position, 0)).unwrap();
}

#[test]
fn terminal_occupancy_and_repeated_legal_insertions_clear_before_the_bound() {
    let t = compile(&terminal_junction(8_500));
    for i in [0, 1] {
        let p = &t.paths()[i];
        let target = p.clear_mm + LENGTH;
        let station = target + GAP + LENGTH;
        let mut w = audited(input(&t, profiles(), 1)).unwrap();
        let route = register(&mut w, &t)[i];
        let h = spawn(&mut w, route, 0, 36_000, 0);
        let first = w.spawn_vehicle(at(p, route, station + 2, 0)).unwrap();
        w.step(TickInput::new(STEP)).unwrap();
        assert!(w.conflict_reservation(h).is_some());
        assert!(front(&t, i, w.vehicle(first).unwrap()) >= station + 2);
        w.despawn_vehicle(first).unwrap();
        for d in [0, 1] {
            let before = w.capture_snapshot().unwrap();
            assert_eq!(
                w.spawn_vehicle(at(p, route, station + d, 0)),
                Err(SpawnError::UnsafeFollower { follower: h })
            );
            assert_eq!(before, w.capture_snapshot().unwrap());
        }
        w.spawn_vehicle(at(p, route, station + 2, 0)).unwrap();
        let mut cold =
            matrix::resume_input(&w.capture_snapshot().unwrap(), input(&t, profiles(), 3));
        let mut release = None;
        for tick in 2..=4_000 {
            w.step(TickInput::new(STEP)).unwrap();
            cold.step(TickInput::new(STEP)).unwrap();
            let saved = matrix::equal(&w, &cold);
            let left = target - front(&t, i, w.vehicle(h).unwrap());
            assert_eq!(w.conflict_reservation(h).is_some(), left > 0);
            if left <= 0 {
                release = Some(tick);
                break;
            }
            if tick == 100 {
                cold = matrix::resume_input(&saved, input(&t, profiles(), 3));
            }
            for world in [&mut w, &mut cold] {
                replace_last(world, p, station + 2);
            }
        }
        let bound = t.signal().unwrap().clearance[i].clear_ms / 100;
        let tick = release.unwrap();
        assert!(tick <= bound);
        assert!(w.state.conflict_read().duties().is_empty());
        // 清空之后停止反复插车，检查最后一次生成的前车和本车都能完成。
        let drained = (tick + 1..=tick + 400)
            .find(|_| {
                w.step(TickInput::new(STEP)).unwrap();
                cold.step(TickInput::new(STEP)).unwrap();
                matrix::equal(&w, &cold);
                w.state
                    .committed
                    .live_order
                    .iter()
                    .all(|&v| w.vehicle(v).unwrap().status() == VehicleStatus::Completed)
            })
            .unwrap();
        assert!(w.state.conflict_read().committed_reservations().is_empty());
        assert!(w.state.conflict_read().duties().is_empty());
        eprintln!("terminal path={i} release={tick} bound={bound} drained={drained}");
    }
}

#[test]
fn a_slow_leader_really_owes_space_before_the_last_release() {
    let mut j = terminal_junction(8_500);
    j.signal.as_mut().unwrap().controllers[0].phases_ms[0] = 600_000;
    let t = compile(&j);
    let mut slow = test_profiles::car("slow", "motor");
    slow.iidm.desired_speed_meters_per_second = 0.15;
    let fleet = test_profiles::compile(MODULE, &[slow, test_profiles::car("fast", "motor")]);
    let slow = fleet
        .profiles()
        .iter()
        .position(|p| p.desired_speed_mm_s() == 150)
        .unwrap() as u32;
    let mut w = audited(input(&t, fleet.clone(), 1)).unwrap();
    let route = register(&mut w, &t)[0];
    let lead = spawn(&mut w, route, slow, 36_000, 0);
    let last = spawn(&mut w, route, 1 - slow, 20_000, 0);
    let mut cold = None;
    let mut owed = None;
    let mut released = None;
    for tick in 1..=6_000 {
        w.step(TickInput::new(STEP)).unwrap();
        if let Some(other) = &mut cold {
            TrafficWorld::step(other, TickInput::new(STEP)).unwrap();
            matrix::equal(&w, other);
        }
        if !w.state.conflict_read().duties().is_empty() && owed.is_none() {
            assert!(w.conflict_reservation(last).is_some());
            owed = Some(tick);
            let saved = w.capture_snapshot().unwrap();
            // 在终点前 1 mm 放车，本车的目标外仍有 3,999 mm，受阻的是负义务的慢车。
            let p = &t.paths()[0];
            let end = *p.stations_mm.last().unwrap();
            assert_eq!(end - 1 - 2 * LENGTH - p.clear_mm, 3_999);
            assert_eq!(
                w.spawn_vehicle(at(p, route, end - 1, 0)),
                Err(SpawnError::UnsafeFollower { follower: lead })
            );
            assert_eq!(saved, w.capture_snapshot().unwrap());
            let resume = || matrix::resume_input(&saved, input(&t, fleet.clone(), 3));
            let mut control = resume();
            let last = *control.state.committed.live_order.last().unwrap();
            let route = control.vehicle(last).unwrap().route();
            control.despawn_vehicle(last).unwrap();
            assert!(control.state.conflict_read().duties().is_empty());
            control.spawn_vehicle(at(p, route, end - 1, 0)).unwrap();
            cold = Some(resume());
        }
        if owed.is_some() && released.is_none() && w.conflict_reservation(last).is_none() {
            released = Some(tick);
        }
        if [lead, last]
            .iter()
            .all(|&h| w.vehicle(h).unwrap().status() == VehicleStatus::Completed)
        {
            eprintln!("mixed duty={owed:?} release={released:?} drained={tick}");
            assert!(owed.is_some() && released.is_some());
            assert!(w.state.conflict_read().duties().is_empty());
            assert!(w.state.conflict_read().committed_reservations().is_empty());
            return;
        }
    }
    panic!("mixed queue did not drain, owed={owed:?} released={released:?}");
}

fn original_long_exit() -> Junction {
    let mut j = crossing();
    j.roads[3].outside_mm = 50_000;
    let mut signal = matrix::signal();
    signal.controllers[0].phases_ms = [100, 4_900, 40_000];
    for c in &mut signal.clearance {
        c.entry_ms = 4_900;
        c.clear_ms = 40_000;
    }
    j.signal = Some(signal);
    j
}

#[test]
fn original_forty_second_all_red_keeps_a_slow_vehicle_and_releases_only_on_clearance() {
    let t = compile(&original_long_exit());
    let mut slow = test_profiles::car("slow", "motor");
    slow.iidm.desired_speed_meters_per_second = 0.15;
    let fleet = test_profiles::compile(MODULE, &[slow]);
    for i in [0, 1] {
        let mut w = TrafficWorld::install(input(&t, fleet.clone(), 1)).unwrap();
        assert!(matches!(
            w.verify_clearance_timing(),
            Err(ClearanceError::Progress {
                required_mm: 400,
                available_mm: 15,
                ..
            })
        ));
        let r = register(&mut w, &t)[i];
        let car = spawn(&mut w, r, 0, 35_990, 150);
        let mut cold = None;
        let mut release = None;
        for tick in 1..=8500 {
            w.step(TickInput::new(STEP)).unwrap();
            if let Some(other) = &mut cold {
                TrafficWorld::step(other, TickInput::new(STEP)).unwrap();
                if (449..=451).contains(&tick)
                    || tick % 100 == 0
                    || !w.latest_clearance_events().is_empty()
                {
                    matrix::equal(&w, other);
                } else {
                    assert_eq!(w.latest_clearance_events(), other.latest_clearance_events());
                    assert_eq!(
                        w.latest_conflict_decisions(),
                        other.latest_conflict_decisions()
                    );
                    assert_eq!(
                        w.latest_transition_events(),
                        other.latest_transition_events()
                    );
                }
            }
            let tail = front(&t, i, w.vehicle(car).unwrap()) - LENGTH;
            let held = tail < t.paths()[i].clear_mm;
            assert_eq!(w.conflict_reservation(car).is_some(), held);
            assert_eq!(w.clearance_overrun(car).is_some(), held && tick >= 450);
            let events = w.latest_clearance_events();
            if tick == 450 || (!held && release.is_none()) {
                assert_eq!(events.len(), 1);
                let e = events[0];
                assert_eq!(e.observation.acquired_tick, 1);
                assert_eq!(e.observation.deadline_ms, 45_000);
                assert_eq!(e.observation.observed_at_ms, tick * STEP);
                if tick == 450 {
                    assert!(held);
                    assert_eq!(e.kind, crate::ClearanceEventKind::Overdue);
                } else {
                    assert!(tick > 450);
                    assert_eq!(e.kind, crate::ClearanceEventKind::ClearedLate);
                    release = Some(tick);
                }
            } else {
                assert!(events.is_empty());
            }
            if (449..=451).contains(&tick) || release == Some(tick) {
                let snap = w.capture_snapshot().unwrap();
                let restarted = matrix::resume_with(&t, &snap, fleet.clone());
                assert_eq!(
                    w.clearance_overrun(car),
                    restarted.clearance_overrun(owner(&restarted))
                );
                assert!(restarted.latest_clearance_events().is_empty());
                if tick == 450 {
                    // 移除车是命令，不是车尾清空，不得记录迟到释放。
                    let mut removed = matrix::resume_with(&t, &snap, fleet.clone());
                    let old = owner(&removed);
                    removed.despawn_vehicle(old).unwrap();
                    removed.step(TickInput::new(STEP)).unwrap();
                    assert!(removed.clearance_overrun(old).is_none());
                    assert!(removed.latest_clearance_events().is_empty());
                }
                cold = Some(restarted);
            }
            if drained(&w) {
                let late = release.unwrap();
                assert!(drained(cold.as_ref().unwrap()));
                matrix::equal(&w, cold.as_ref().unwrap());
                eprintln!("original all-red=40000 path={i} due=450 release={late} drained={tick}");
                break;
            }
            assert!(tick < 8500);
        }
    }
}

#[test]
fn renewing_the_second_leader_blocks_the_grant_instead_of_missing_a_deadline() {
    let mut j = original_long_exit();
    let t = compile(&j);
    j.signal = None;
    let unsigned = compile(&j);
    j.signal = Some(conservative_signal(&unsigned));
    // §4.9 的空间条件成立，短出口的损失拍数与原进度声明都不够。
    for trial in [&compile(&j), &t] {
        assert!(matches!(
            audited(input(trial, profiles(), 1)),
            Err(ClearanceError::Missing { .. })
        ));
    }
    // 同一路口移除信号后保持最小间距合同，能复现原来的不动点。
    for i in [0, 1] {
        pin_queue(&unsigned, i, false);
        pin_queue(&t, i, true);
    }
}

fn pin_queue(t: &Trial, i: usize, timed: bool) {
    let p = &t.paths()[i];
    let target = p.clear_mm + LENGTH;
    let station = target + GAP + LENGTH;
    let farther = station + GAP + LENGTH;
    let mut w = TrafficWorld::install(input(t, profiles(), 1)).unwrap();
    let route = register(&mut w, t)[i];
    let h = spawn(&mut w, route, 0, 36_000, 0);
    let first = w.spawn_vehicle(at(p, route, station, 0)).unwrap();
    w.spawn_vehicle(at(p, route, farther, 0)).unwrap();
    let mut cold = matrix::resume(t, &w.capture_snapshot().unwrap());
    let mut control = None;
    let fixed = [260, 200][i];
    for tick in 1..=450 {
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        let saved = matrix::equal(&w, &cold);
        assert_eq!(w.conflict_reservation(h).is_some(), !timed);
        assert!(w.state.clearance_windows(h).is_none());
        if timed {
            let v = w.vehicle(h).unwrap();
            assert_eq!(
                (v.route_edge_index(), v.progress_mm(), v.speed_mm_s()),
                (0, 36_000, 0)
            );
            if tick == 1 {
                assert_eq!(
                    w.latest_conflict_decisions()[0].outcome(),
                    crate::ConflictDecisionOutcome::NoGrant(
                        crate::ConflictNoGrantReason::DownstreamStorageBoundary
                    )
                );
            }
        }
        assert!(w.state.conflict_read().duties().is_empty());
        let leader = w.vehicle(first).unwrap();
        assert_eq!(
            (front(t, i, leader), leader.speed_mm_s(), leader.carry_um()),
            (station, 0, 0)
        );
        if !timed && tick >= fixed {
            let v = w.vehicle(h).unwrap();
            assert_eq!(
                (target - front(t, i, v), v.speed_mm_s(), v.carry_um()),
                (2, 0, 999)
            );
        }
        if tick == fixed {
            cold = matrix::resume(t, &saved);
            control = Some(matrix::resume(t, &saved));
        }
        for world in [&mut w, &mut cold] {
            replace_last(world, p, farther);
        }
    }
    if timed {
        // 下个绿灯前停发命令，实际越门并排空，不把未产生预约当作释放。
        let mut entered = false;
        for tick in 451..=1200 {
            w.step(TickInput::new(STEP)).unwrap();
            cold.step(TickInput::new(STEP)).unwrap();
            matrix::equal(&w, &cold);
            entered |= w.state.clearance_windows(h).is_some();
            if drained(&w) {
                assert!(entered);
                eprintln!("second leader path={i} waiting=450 drained={tick}");
                return;
            }
        }
        panic!("queue never drained after insertions ceased");
    }
    let mut free = control.unwrap();
    for tick in fixed + 1..450 {
        free.step(TickInput::new(STEP)).unwrap();
        if free.conflict_reservation(owner(&free)).is_none() {
            assert_eq!(tick, fixed + 4);
            eprintln!(
                "unsignalled path={i} fixed={fixed}..450 remaining_um=1001 control_release={tick}"
            );
            return;
        }
    }
    panic!("deleting only the repeated command should release the reservation");
}

fn drained(w: &TrafficWorld) -> bool {
    w.state
        .committed
        .live_order
        .iter()
        .all(|&v| w.vehicle(v).unwrap().status() == VehicleStatus::Completed)
        && w.state.conflict_read().committed_reservations().is_empty()
        && w.state.conflict_read().duties().is_empty()
}

#[test]
fn a_slow_car_keeps_its_reservation_and_reports_once_across_cold_restore() {
    let mut j = terminal_junction(8_500);
    let base = compile(&j);
    let mut signal = matrix::signal();
    signal.controllers[0].phases_ms = [100, 100, 18_800];
    for (c, p) in signal.clearance.iter_mut().zip(base.paths()) {
        c.entry_ms = 100;
        c.distance_mm = p.clear_mm as u32 + p.max_length_mm;
        c.clear_ms = 18_800;
    }
    j.signal = Some(signal);
    let t = compile(&j);
    let p = &t.paths()[0];
    let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
    let r = register(&mut w, &t)[0];
    let h = spawn(&mut w, r, 0, 36_000, 0);
    let wall = p.clear_mm + 2 * LENGTH + GAP + 2;
    w.spawn_vehicle(at(p, r, wall, 0)).unwrap();
    for tick in 1..189 {
        w.step(TickInput::new(STEP)).unwrap();
        assert!(
            w.conflict_reservation(h).is_some(),
            "unexpected release at {tick}"
        );
        replace_last(&mut w, p, wall);
    }
    // 用同一 LFCA、同一份几何依据重新装载，但省去全部时间声明。
    let no_timing = |snapshot: &crate::CapturedSnapshot| {
        let mut setup = input(&t, profiles(), 3);
        let (_, geometry) = rebuild(&t);
        let proof = BorrowedTurnEvidence::with_geometry(&setup, geometry, |_| None);
        setup.source = setup.source.with_borrowed_turn_evidence(Arc::new(proof));
        let world = matrix::resume_input(snapshot, setup);
        assert!(matches!(
            world.verify_clearance_timing(),
            Err(ClearanceError::Missing { .. })
        ));
        world
    };
    let mut cold = no_timing(&w.capture_snapshot().unwrap());
    // 先走完第 189 拍。第 190 拍刚好到期，两个世界都要提交并保持占用。
    for world in [&mut w, &mut cold] {
        world.step(TickInput::new(STEP)).unwrap();
        replace_last(world, p, wall);
    }
    matrix::equal(&w, &cold);
    for world in [&mut w, &mut cold] {
        let car = owner(world);
        assert!(world.clearance_overrun(car).is_none());
        world.step(TickInput::new(STEP)).unwrap();
        let info = world.clearance_overrun(car).unwrap();
        assert_eq!(info.observed_at_ms, 19_000);
        assert_eq!(info.deadline_ms, 19_000);
        assert_eq!(info.acquired_tick, 1);
        assert!(world.conflict_reservation(car).is_some());
        let events = world.latest_clearance_events().to_vec();
        assert_eq!(
            events,
            [crate::ClearanceEvent {
                kind: crate::ClearanceEventKind::Overdue,
                observation: info
            }]
        );
        let snap = world.capture_snapshot().unwrap();
        assert!(world.step(TickInput::new(STEP + 1)).is_err());
        assert_eq!(world.latest_clearance_events(), events);
        assert_eq!(snap, world.capture_snapshot().unwrap());
    }
    let snap = matrix::equal(&w, &cold);
    cold = no_timing(&snap);
    assert!(cold.latest_clearance_events().is_empty());
    assert_eq!(
        cold.clearance_overrun(owner(&cold)).unwrap().deadline_ms,
        19_000
    );
    let mut late = None;
    for tick in 191..2000 {
        for world in [&mut w, &mut cold] {
            world.step(TickInput::new(STEP)).unwrap();
        }
        matrix::equal(&w, &cold);
        if let [e] = w.latest_clearance_events() {
            assert_eq!(e.kind, crate::ClearanceEventKind::ClearedLate);
            assert_eq!(e.observation.vehicle, h);
            assert_eq!(e.observation.observed_at_ms, tick * STEP);
            assert_eq!(e.observation.deadline_ms, 19_000);
            assert!(w.clearance_overrun(h).is_none());
            assert!(w.conflict_reservation(h).is_none());
            assert!(late.replace(tick).is_none());
        } else {
            assert!(w.latest_clearance_events().is_empty());
        }
        if drained(&w) {
            eprintln!("slow car due=190 late_release={late:?} drained={tick}");
            assert!(late.is_some());
            return;
        }
    }
    panic!("slow car did not drain");
}
