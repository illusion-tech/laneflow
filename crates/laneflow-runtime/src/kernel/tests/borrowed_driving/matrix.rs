use super::*;
use crate::admin::snapshot_digest::canonical_state_preimage;
use sweep::{SMALL, Track};

pub(super) fn resume(trial: &Trial, snapshot: &crate::CapturedSnapshot) -> TrafficWorld {
    resume_with(trial, snapshot, profiles())
}

pub(super) fn resume_with(
    trial: &Trial,
    snapshot: &crate::CapturedSnapshot,
    fleet: test_profiles::Profiles,
) -> TrafficWorld {
    resume_input(snapshot, input(trial, fleet, 3))
}

pub(super) fn resume_input(
    snapshot: &crate::CapturedSnapshot,
    fresh: WorldInstallInput,
) -> TrafficWorld {
    let state = crate::restore_lfrs(
        &crate::encode_lfrs(snapshot),
        fresh.revision,
        fresh.profiles,
        fresh.source,
        fresh.config,
        fresh.execution,
        crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
    )
    .unwrap()
    .into_world();
    let captured = state.capture_snapshot().unwrap();
    assert_eq!(
        canonical_state_preimage(&captured).unwrap(),
        canonical_state_preimage(snapshot).unwrap()
    );
    state
}

pub(super) fn equal(a: &TrafficWorld, b: &TrafficWorld) -> crate::CapturedSnapshot {
    // 冷恢复可先分配已完成或停放的车辆。用更新顺序找回同一辆车，
    // 只替换进程句柄，其余字段、次序和批次长度均须逐项相等。
    let left = &a.state.committed.live_order;
    let right = &b.state.committed.live_order;
    assert_eq!(left.len(), right.len());
    let remap = |h| left[right.iter().position(|&v| v == h).expect("event vehicle")];
    macro_rules! compare_by_vehicle {
        ($rows:ident) => {{
            let (x, y) = (a.$rows(), b.$rows());
            assert_eq!(x.len(), y.len());
            for (x, mut y) in x.iter().zip(y.iter().copied()) {
                y.vehicle = remap(y.vehicle);
                assert_eq!(*x, y);
            }
        }};
    }
    compare_by_vehicle!(latest_conflict_decisions);
    compare_by_vehicle!(latest_transition_events);
    compare_by_vehicle!(latest_waiting_decisions);
    let (x, y) = (a.latest_clearance_events(), b.latest_clearance_events());
    assert_eq!(x.len(), y.len());
    for (x, mut y) in x.iter().zip(y.iter().copied()) {
        y.observation.vehicle = remap(y.observation.vehicle);
        assert_eq!(*x, y);
    }
    equal_state(a, b)
}

// 冷恢复不重新发出上一拍的裁决和事件。首个新拍前比较已提交状态和事件游标。
pub(super) fn equal_state(a: &TrafficWorld, b: &TrafficWorld) -> crate::CapturedSnapshot {
    assert_eq!(a.event_cursor(), b.event_cursor());
    let snapshot = a.capture_snapshot().unwrap();
    let other = b.capture_snapshot().unwrap();
    assert_eq!(
        canonical_state_preimage(&snapshot).unwrap(),
        canonical_state_preimage(&other).unwrap()
    );
    let digest = crate::deterministic_state_digest(&snapshot).unwrap();
    for w in [a, b] {
        assert_eq!(
            digest,
            w.direct_state_digest(crate::SnapshotDigestLimits::new(1 << 20))
                .unwrap()
        );
    }
    snapshot
}

pub(super) fn drive(j: Junction, paths: [usize; 2], starts: [u32; 2]) {
    let t = compile(&j);
    let mut world = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
    let routes = register(&mut world, &t);
    let tracks = paths.map(|p| Track::read(&world.revision(), &t.paths()[p], SMALL));
    // 错位停止线可能切开进口。按整条路线的站位放车。
    let cars = [0, 1].map(|i| {
        let p = &t.paths()[paths[i]];
        let start = p.stations_mm[0] + i64::from(starts[i]);
        world
            .spawn_vehicle(boundaries::at(p, routes[paths[i]], start, 3_000))
            .unwrap()
    });
    let mut other = resume(&t, &world.capture_snapshot().unwrap());
    let mut crossed = [false; 2];
    let mut released = [false; 2];
    let mut last = [false; 2];
    let mut middle = [false; 2];
    let mut previous = world.capture_snapshot().unwrap();
    let position = |w: &TrafficWorld, i: usize| {
        let state = w.vehicle(cars[i]).unwrap();
        front(&t, paths[i], state) * 1_000 + i64::from(state.carry_um())
    };
    for tick in 1..=1_500 {
        let old = [0, 1].map(|i| position(&world, i));
        let active = cars.map(|h| world.vehicle(h).unwrap().status() == VehicleStatus::Active);
        world.step(TickInput::new(STEP)).unwrap();
        other.step(TickInput::new(STEP)).unwrap();
        let snapshot = equal(&world, &other);
        let now = [0, 1].map(|i| position(&world, i));
        let swept = [0, 1].map(|i| tracks[i].sweep(SMALL, old[i], now[i]));
        if active == [true, true] {
            assert!(
                sweep::separated(&swept[0], &swept[1]),
                "tick {tick}, {old:?} -> {now:?}"
            );
        }
        let holds = cars.map(|h| world.conflict_reservation(h).is_some());
        if paths[0] != paths[1] {
            assert_ne!(holds, [true, true]);
        }
        let mut checkpoint = false;
        for i in 0..2 {
            let proof = &t.paths()[paths[i]];
            let head = now[i].div_euclid(1_000);
            assert_eq!(
                holds[i],
                expects_reservation(proof, world.vehicle(cars[i]).unwrap(), 0, 4_500),
                "tick {tick}, path {i}, head {head}"
            );
            if holds[i] && !last[i] {
                assert!(!crossed[i]);
                if proof.steering.is_some()
                    && t.paths()[paths[1 - i]].steering.is_none()
                    && starts[0] == starts[1]
                {
                    assert!(released[1 - i], "the ordinary path has priority");
                }
                if i == 1 && paths[0] == paths[1] && last[0] {
                    assert!(old[0] >= 1_000 * (proof.exit_mm + 4_500));
                }
                crossed[i] = true;
                checkpoint = true;
            }
            if holds[i] && head >= proof.clear_mm / 2 && !middle[i] {
                middle[i] = true;
                checkpoint = true;
            }
            if !holds[i] && last[i] {
                assert!(head - 4_500 >= proof.clear_mm);
                let mut at_release = resume(&t, &previous);
                at_release.step(TickInput::new(STEP)).unwrap();
                equal(&world, &at_release);
                released[i] = true;
                checkpoint = true;
            }
        }
        if checkpoint {
            other = resume(&t, &snapshot);
        }
        previous = snapshot;
        last = holds;
        if cars
            .iter()
            .all(|&h| world.vehicle(h).unwrap().status() == VehicleStatus::Completed)
        {
            assert_eq!(
                (crossed, middle, released),
                ([true; 2], [true; 2], [true; 2])
            );
            assert_eq!(holds, [false; 2]);
            assert!(
                world
                    .state
                    .conflict_read()
                    .committed_reservations()
                    .is_empty()
            );
            assert!(world.state.conflict_read().duties().is_empty());
            return;
        }
    }
    panic!("queue did not drain");
}

pub(super) fn signal() -> turn::Signal {
    turn::Signal {
        controllers: vec![turn::Controller {
            phases_ms: [20_000, 5_000, 20_000],
            offset_ms: 0,
        }],
        path_groups: vec![(0, 0), (0, 0)],
        step_ms: 100,
        clearance: vec![
            turn::Clearance {
                entry_ms: 5_000,
                clear_ms: 20_000,
                distance_mm: 70_000,
                lost_steps: 25,
                progress_mm: 400
            };
            2
        ],
    }
}

#[test]
fn a_green_conflicting_approach_waits_past_all_red_until_the_actual_tail_clears() {
    use laneflow_static_contract::SignalAspect::{Green, Red, Yellow};
    for first in [0, 1] {
        let mut j = junction();
        let mut plan = signal();
        plan.path_groups = if first == 0 {
            vec![(0, 0), (0, 1)]
        } else {
            vec![(0, 1), (0, 0)]
        };
        plan.controllers[0].phases_ms = [3000, 1000, 100];
        plan.clearance.clear();
        j.signal = Some(plan);
        let t = compile(&j);
        assert!(matches!(t.verify_timing(), Err(turn::Failure::Missing(_))));
        let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
        assert!(matches!(
            w.verify_clearance_timing(),
            Err(crate::ClearanceError::Missing { .. })
        ));
        let routes = register(&mut w, &t);
        let a = spawn(&mut w, routes[first], 0, 36_000, 0);
        let b = spawn(&mut w, routes[1 - first], 0, 36_000, 0);
        let revision = w.revision();
        let paths = revision.traffic().maneuvers();
        let group = |i: usize| {
            let edge = t.paths()[i].maneuver_edges()[0];
            let id = revision.identity().ordinal(edge).unwrap();
            let path = revision
                .traffic()
                .maneuvers()
                .transition_candidates(id)
                .unwrap()[0];
            let gate = paths
                .maneuver_path(path.maneuver_path())
                .unwrap()
                .maneuver_gates()[0];
            revision
                .traffic()
                .relations()
                .gate_signal_group(gate)
                .unwrap()
                .index()
        };
        let (ga, gb) = (group(first), group(1 - first));
        let mut cold = resume(&t, &w.capture_snapshot().unwrap());
        let (mut violation, mut release, mut granted) = (None, None, None);
        let mut blocked = 0;
        for tick in 1..1200 {
            let pos = ((tick - 1) * STEP) % 8200;
            let light = |ms| match ms {
                0..3000 => Green,
                3000..4000 => Yellow,
                _ => Red,
            };
            assert_eq!(w.state.committed.signal_aspects[ga], light(pos));
            let opposing = light((pos + 4100) % 8200);
            assert_eq!(w.state.committed.signal_aspects[gb], opposing);
            w.step(TickInput::new(STEP)).unwrap();
            cold.step(TickInput::new(STEP)).unwrap();
            let snapshot = equal(&w, &cold);
            let held = w.conflict_reservation(a).is_some();
            let entered = w.conflict_reservation(b).is_some();
            assert!(!(held && entered));
            for e in w
                .latest_clearance_events()
                .iter()
                .filter(|e| e.observation.vehicle == a)
            {
                assert_eq!(e.observation.deadline_ms, 4100);
                assert_eq!(e.observation.observed_at_ms, tick * STEP);
                match e.kind {
                    crate::ClearanceEventKind::Overdue => {
                        assert!(held && violation.replace(tick).is_none());
                        assert_eq!(tick, 41);
                        cold = resume(&t, &snapshot);
                        assert!(cold.latest_clearance_events().is_empty());
                    }
                    crate::ClearanceEventKind::ClearedLate => {
                        assert!(release.replace(tick).is_none());
                        assert!(!held && !entered);
                        assert!(
                            front(&t, first, w.vehicle(a).unwrap())
                                >= t.paths()[first].clear_mm + 4500
                        );
                    }
                }
            }
            if held && tick >= 41 {
                assert!(w.clearance_overrun(a).is_some());
                assert!(front(&t, 1 - first, w.vehicle(b).unwrap()) <= 0);
                if opposing == Green
                    && w.latest_conflict_decisions().iter().any(|d| {
                        d.vehicle() == b
                            && d.outcome()
                                == crate::ConflictDecisionOutcome::NoGrant(
                                    crate::ConflictNoGrantReason::ConflictOccupied,
                                )
                    })
                {
                    blocked += 1;
                }
            }
            if entered && granted.is_none() {
                assert!(tick > release.unwrap());
                assert_eq!(opposing, Green);
                granted = Some(tick);
            }
            if [a, b]
                .iter()
                .all(|&h| w.vehicle(h).unwrap().status() == VehicleStatus::Completed)
            {
                assert!(
                    violation.is_some() && release.is_some() && granted.is_some() && blocked > 0
                );
                assert!(w.state.conflict_read().committed_reservations().is_empty());
                eprintln!(
                    "overrun first={first} due=41 blocked_green={blocked} release={release:?} next={granted:?} drained={tick}"
                );
                break;
            }
            assert!(tick < 1199);
        }
    }
}

#[test]
fn ordinary_and_borrowed_approach_the_same_zone() {
    for signalled in [false, true] {
        let mut j = junction();
        j.signal = signalled.then(signal);
        drive(j, [0, 1], [32_000; 2]);
    }
}

#[test]
fn separate_groups_obey_their_own_gate_and_the_full_all_red_interval() {
    for groups in [[0, 1], [1, 0]] {
        let mut j = junction();
        let mut plan = signal();
        plan.path_groups = groups.map(|g| (0, g)).to_vec();
        plan.controllers[0].offset_ms = 101;
        plan.controllers[0].phases_ms[2] += 100;
        for c in &mut plan.clearance {
            c.entry_ms += 1;
        }
        j.signal = Some(plan);
        let t = compile(&j);
        let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
        let routes = register(&mut w, &t);
        let cars = [0, 1].map(|i| spawn(&mut w, routes[i], 0, 32_000, 3_000));
        let mut seen = [false; 2];
        let mut cold = resume(&t, &w.capture_snapshot().unwrap());
        let mut finished = false;
        for tick in 0..1200 {
            let time = tick * STEP + 101;
            w.step(TickInput::new(STEP)).unwrap();
            cold.step(TickInput::new(STEP)).unwrap();
            let snap = equal(&w, &cold);
            for i in [0, 1] {
                let start = u64::from(groups[i]) * 45_100;
                let head = front(&t, i, w.vehicle(cars[i]).unwrap());
                let held = w.conflict_reservation(cars[i]).is_some();
                if !seen[i] && held {
                    assert!((start..start + 25_000).contains(&time));
                    let window = w.state.clearance_windows(cars[i]).unwrap();
                    assert_eq!(window.original.deadline_ms, start + 45_100 - 101);
                    seen[i] = true;
                    cold = resume(&t, &snap);
                }
                if !seen[i] {
                    assert!(head <= 0);
                }
                if time >= start + 45_100 {
                    assert!(seen[i] && !held && head >= t.paths()[i].clear_mm + 4500);
                }
            }
            if cars
                .iter()
                .all(|&h| w.vehicle(h).unwrap().status() == VehicleStatus::Completed)
            {
                finished = true;
                break;
            }
        }
        assert!(finished && seen == [true, true]);
    }
}

#[test]
fn a_direct_ordinary_turn_is_still_gated_through_its_exit() {
    let mut j = junction();
    j.roads[2].internal_mm = 0;
    j.roads[3].internal_mm = 0;
    j.roads[3].boundary_mm = j.roads[2].boundary_mm;
    j.roads[3].outside_mm = 80_000;
    let t = compile(&j);
    let p = &t.paths()[1];
    assert_eq!(p.maneuver_edges().len(), 2);
    assert_eq!(t.occurrence(p.maneuver_edges()).unwrap(), 1);
    assert!(p.exit_mm == 0 && p.clear_mm > 0);
    assert!(
        t.occurrence(&[
            p.maneuver_edges()[0],
            *t.paths()[0].maneuver_edges().last().unwrap()
        ])
        .is_err()
    );
    drive(j, [0, 1], [32_000; 2]);
}

pub(super) fn outer_swings() -> Junction {
    let mut j = junction();
    j.roads[2] = road(3, [2_010, -30_000], Heading::North);
    j.roads[3] = road(4, [2_010, 30_000], Heading::North);
    j.roads.push(road(5, [12_000, 2_060], Heading::West));
    j.roads.push(road(6, [-12_000, 2_060], Heading::West));
    j.paths.push(Movement {
        entry: 4,
        exit: 5,
        ..j.paths[1]
    });
    j
}

#[test]
fn both_outer_swings_protect_distinct_traffic_streams() {
    let j = outer_swings();
    let t = compile(&j);
    eprintln!("outer zones={:?}", t.zones());
    let early = t.zones().iter().find(|z| z.pair == [0, 1]).unwrap();
    let late = t.zones().iter().find(|z| z.pair == [0, 2]).unwrap();
    assert!(early.end[0] < late.first[0]);
    assert!(late.last[1] > t.paths()[2].exit_mm);
    for partner in [1, 2] {
        drive(j.clone(), [0, partner], [32_000; 2]);
    }
}

#[test]
fn opposing_traffic_uses_the_actual_staggered_gates() {
    let mut j = junction();
    j.roads[2] = road(3, [-10_000, 30_000], Heading::South);
    j.roads[3] = road(1, [-10_000, -36_000], Heading::South);
    j.roads.push(road(4, [-30_000, 6_000], Heading::West));
    j.paths.push(Movement {
        exit: 4,
        ..j.paths[0]
    });
    let mut close = j.clone();
    close.roads[2].boundary_mm[1] = 2_000;
    let limits = CompileProfile::single_network_1m_stable_entities();
    let Err(turn::Failure::Adjust(needs)) =
        turn::verify(std::slice::from_ref(&close), &limits, u64::MAX)
    else {
        panic!("the near stop cannot protect both turns");
    };
    let need = needs.iter().find(|n| n.road == 2).unwrap();
    assert!(need.bound_mm <= 0 && !need.fixed);
    let trial = turn::verify(&[close, j.clone()], &limits, u64::MAX).unwrap();
    assert_eq!(trial.objects(), compile(&j).objects());
    for path in [0, 2] {
        let pair = if path == 0 { [0, 1] } else { [1, 2] };
        assert!(trial.zones().iter().any(|z| z.pair == pair));
        drive(j.clone(), [path, 1], [27_000, 31_000]);
    }
}

#[test]
fn mutual_turns_are_exclusive() {
    for signalled in [false, true] {
        let mut j = junction();
        j.roads[2] = road(4, [-30_000, -10_000], Heading::East);
        j.roads[3] = road(5, [-8_000, 30_000], Heading::North);
        j.paths[1].shape = j.paths[0].shape;
        j.signal = signalled.then(signal);
        drive(j, [0, 1], [32_000; 2]);
    }
}

pub(super) fn shared(entry: bool) -> Junction {
    let mut j = junction();
    j.paths[1] = if entry {
        j.roads[2] = road(2, [-30_000, 6_000], Heading::West);
        Movement {
            exit: 2,
            ..j.paths[0]
        }
    } else {
        j.roads[2] = road(1, [6_000, -30_000], Heading::North);
        Movement {
            entry: 2,
            ..j.paths[0]
        }
    };
    j.roads.pop();
    j
}

#[test]
fn same_entry_and_common_exit() {
    for paths in [[0, 1], [1, 0]] {
        for signalled in [false, true] {
            let mut split = shared(true);
            let mut merge = shared(false);
            split.signal = signalled.then(signal);
            merge.signal = signalled.then(signal);
            drive(split, paths, [32_000, 20_000]);
            drive(merge, paths, [32_000, 31_000]);
        }
    }
}

#[test]
fn following_through_each_clearance_exit_order() {
    let mut exterior = junction();
    for r in &mut exterior.roads[2..] {
        r.boundary_mm[0] = -30_000;
    }
    for (j, order) in [
        (junction(), std::cmp::Ordering::Less),
        (shared(false), std::cmp::Ordering::Equal),
        (exterior, std::cmp::Ordering::Greater),
    ] {
        let t = compile(&j);
        let p = &t.paths()[0];
        assert_eq!(p.clear_mm.cmp(&p.exit_mm), order);
        let boundary = p.exit_mm.min(p.clear_mm);
        for d in [-1, 0, 1] {
            let released = t.check_unreserved(0, boundary + 4_500 + d, 4_500).is_ok();
            assert_eq!(released, boundary + d >= p.clear_mm);
            let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
            let route = register(&mut w, &t)[0];
            let before = w.capture_snapshot().unwrap();
            let actual = w.spawn_vehicle(boundaries::at(p, route, boundary + 4_500 + d, 0));
            if released {
                let placed = actual.unwrap();
                assert!(w.conflict_reservation(placed).is_none());
                let mut cold = resume(&t, &w.capture_snapshot().unwrap());
                w.step(TickInput::new(STEP)).unwrap();
                cold.step(TickInput::new(STEP)).unwrap();
                equal(&w, &cold);
            } else {
                assert_eq!(actual, Err(crate::SpawnError::ConflictAuthorityRequired));
                assert_eq!(before, w.capture_snapshot().unwrap());
            }
        }
        drive(j, [0, 0], [32_000, 20_000]);
    }
}
