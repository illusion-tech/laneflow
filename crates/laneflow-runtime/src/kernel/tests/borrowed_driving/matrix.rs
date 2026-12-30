use super::*;
use sweep::{SMALL, Track};

pub(super) fn resume(trial: &Trial, snapshot: &crate::CapturedSnapshot) -> TrafficWorld {
    let fresh = input(trial, profiles(), 3);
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
    assert_eq!(state.capture_snapshot().unwrap(), *snapshot);
    state
}

pub(super) fn equal(a: &TrafficWorld, b: &TrafficWorld) -> crate::CapturedSnapshot {
    assert_eq!(a.latest_conflict_decisions(), b.latest_conflict_decisions());
    assert_eq!(a.latest_transition_events(), b.latest_transition_events());
    assert_eq!(a.latest_waiting_decisions(), b.latest_waiting_decisions());
    assert_eq!(a.event_cursor(), b.event_cursor());
    let snapshot = a.capture_snapshot().unwrap();
    assert_eq!(snapshot, b.capture_snapshot().unwrap());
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

fn drive(j: Junction, paths: [usize; 2], starts: [u32; 2]) {
    let t = compile(&j);
    let mut world = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
    let routes = register(&mut world, &t);
    let tracks = paths.map(|p| Track::read(&world.revision(), &t.paths()[p], SMALL));
    let cars = [0, 1].map(|i| spawn(&mut world, routes[paths[i]], 0, starts[i], 3_000));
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
            let tail = head - 4_500;
            assert_eq!(
                holds[i],
                head > 0 && tail < proof.clear_mm,
                "tick {tick}, path {i}, head {head}"
            );
            if holds[i] && !last[i] {
                assert!(!crossed[i]);
                if j.paths[paths[i]].shape != Shape::Straight
                    && j.paths[paths[1 - i]].shape == Shape::Straight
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
                assert!(tail >= proof.clear_mm);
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
            return;
        }
    }
    panic!("queue did not drain");
}

pub(super) fn signal() -> turn::Signal {
    turn::Signal {
        phases_ms: [20_000, 5_000, 20_000],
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
fn ordinary_and_borrowed_approach_the_same_zone() {
    for signalled in [false, true] {
        let mut j = junction();
        j.signal = signalled.then(signal);
        drive(j, [0, 1], [32_000; 2]);
    }
}

#[test]
fn opposing_traffic_uses_the_actual_staggered_gates() {
    let mut j = junction();
    j.roads[2] = road(3, [-10_000, 30_000], Heading::South);
    j.roads[3] = road(1, [-10_000, -36_000], Heading::South);
    drive(j, [0, 1], [27_000, 31_000]);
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

fn shared(entry: bool) -> Junction {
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
