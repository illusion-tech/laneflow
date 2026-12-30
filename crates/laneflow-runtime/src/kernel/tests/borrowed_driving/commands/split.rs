//! 越门即分流时，通行段、旁支让开位置和出口都从同一最终路网读回。
use super::*;

const ROOM: i64 = 19_500;

fn junction_with_split(straight: bool, common_mm: u32) -> Junction {
    let mut j = matrix::shared(true);
    j.roads[0].internal_mm = common_mm;
    if straight {
        j.roads[2] = road(5, [0, -3_000], Heading::North);
        j.paths[1].shape = Shape::Straight;
    }
    // 第三流横穿出口，把最后接触推进到出口边。保留双方真实通行段。
    j.roads.push(road(3, [-30_000, -30_000], Heading::North));
    j.roads.push(road(
        4,
        [-30_000, if straight { 1_000 } else { 7_000 }],
        Heading::North,
    ));
    j.paths.push(Movement {
        entry: 3,
        exit: 4,
        ..junction().paths[1]
    });
    j
}

pub(super) fn timed(mut j: Junction, room: i64) -> Junction {
    for _ in 0..12 {
        let t = compile(&j);
        let mut ready = true;
        // 共用出口的两条走法都以本轮的输入长度为准。
        let lengths = j.roads.iter().map(|r| r.outside_mm).collect::<Vec<_>>();
        for (p, m) in t.paths().iter().zip(&j.paths) {
            let delta = p.clear_mm + LENGTH + room - p.stations_mm.last().unwrap();
            let road = &mut j.roads[m.exit];
            ready &= delta == 0;
            road.outside_mm = (i64::from(lengths[m.exit]) + delta).try_into().unwrap();
        }
        if ready {
            let mut signal = matrix::signal();
            signal.controllers[0].phases_ms = [120_000, 100, 0];
            signal.path_groups = vec![(0, 0); t.paths().len()];
            let mut c = signal.clearance[0];
            c.entry_ms = 100;
            c.progress_mm = 1;
            c.lost_steps = 1_500_000;
            signal.clearance.clear();
            for p in t.paths() {
                c.distance_mm = (p.clear_mm + i64::from(p.max_length_mm))
                    .try_into()
                    .unwrap();
                c.clear_ms = 100 * (c.distance_mm + c.lost_steps);
                signal.controllers[0].phases_ms[2] =
                    signal.controllers[0].phases_ms[2].max(c.clear_ms);
                signal.clearance.push(c);
            }
            j.signal = Some(signal);
            return j;
        }
    }
    panic!("terminal lengths did not stabilize")
}

#[test]
fn both_orders_hold_the_other_gate_through_the_last_passage() {
    for straight in [false, true] {
        for room in [8_500, ROOM] {
            let t = compile(&timed(junction_with_split(straight, 0), room));
            for p in t.paths() {
                assert!(p.clear_mm >= p.exit_mm);
                assert_eq!(*p.stations_mm.last().unwrap() - p.clear_mm - LENGTH, room);
            }
            let [a, b, ..] = t.paths() else {
                unreachable!()
            };
            assert_eq!(a.maneuver_edges()[0], b.maneuver_edges()[0]);
            assert_ne!(a.maneuver_edges()[1], b.maneuver_edges()[1]);
            for i in [0, 1] {
                drive(&t, i, room, straight);
            }
        }
    }
}

pub(super) fn topology(t: &Trial) -> &'static str {
    let edges = |i: usize| t.paths()[i].maneuver_edges();
    if edges(0).last() != edges(1).last() {
        "split"
    } else if edges(0)[0] == edges(1)[0] {
        "rejoin"
    } else {
        "merge"
    }
}

pub(super) fn drive(t: &Trial, i: usize, room: i64, straight: bool) {
    let mut w = audited(input(t, profiles(), 1)).unwrap();
    let routes = if room == ROOM {
        long_exit::populate(&mut w, t, i, 0, 1_000)
    } else {
        let routes = register(&mut w, t);
        spawn(&mut w, routes[i], 0, 36_000, 1_000);
        routes
    };
    let first = owner(&w);
    let second = spawn(&mut w, routes[1 - i], 0, 20_000, 0);
    let tracks =
        [0, 1].map(|path| sweep::Track::read(&w.revision(), &t.paths()[path], sweep::SMALL));
    let position = |world: &TrafficWorld, car| {
        let state = world.vehicle(car).unwrap();
        let path = if car == second { 1 - i } else { i };
        front(t, path, state) * 1_000 + i64::from(state.carry_um())
    };
    let mut previous = w.capture_snapshot().unwrap();
    let common = t.zones().iter().find(|z| z.pair == [0, 1]).unwrap().end[i];
    let clear = t.paths()[i].clear_mm;
    let mut cold = long_exit::resume(t, &w);
    let mut limit = 0;
    let mut last = u64::MAX;
    let mut partial = false;
    let mut blocked = false;
    let mut released = None;
    let mut granted = None;
    for tick in 1..=1000 {
        let active = w
            .state
            .committed
            .live_order
            .iter()
            .copied()
            .filter(|&car| w.vehicle(car).unwrap().status() == VehicleStatus::Active)
            .map(|car| (car, position(&w, car)))
            .collect::<Vec<_>>();
        for world in [&mut w, &mut cold] {
            world.step(TickInput::new(STEP)).unwrap();
        }
        let saved = matrix::equal(&w, &cold);
        // 从 LFCA 弦与提交余数重建整拍扫掠，包含已在出口上的两辆前车。
        let bodies = active
            .iter()
            .map(|&(car, start)| {
                let path = if car == second { 1 - i } else { i };
                tracks[path].sweep(sweep::SMALL, start, position(&w, car))
            })
            .collect::<Vec<_>>();
        for (index, a) in bodies.iter().enumerate() {
            for b in &bodies[..index] {
                assert!(
                    sweep::separated(a, b),
                    "tick={tick} lead={i} straight={straight}"
                );
            }
        }
        let peer_front = front(t, 1 - i, w.vehicle(second).unwrap());
        assert_eq!(
            w.conflict_reservation(second).is_some(),
            peer_front > 0 && peer_front - LENGTH < t.paths()[1 - i].clear_mm
        );
        let held = w.conflict_reservation(first).is_some();
        let rear = front(t, i, w.vehicle(first).unwrap()) - LENGTH;
        assert_eq!(held, rear < clear);
        assert_eq!(held, w.state.clearance_windows(first).is_some());
        if tick == 1 {
            assert!(held);
            assert_eq!(
                w.state.conflict_read().duties().len(),
                if room == ROOM { 2 } else { 0 }
            );
            limit = w
                .state
                .clearance_windows(first)
                .unwrap()
                .original
                .deadline_ms;
            cold = long_exit::resume(t, &w);
        }
        if released.is_none() {
            let now = long_exit::rank(&w, t, i);
            assert!(now < last);
            last = now;
            assert!(w.conflict_reservation(second).is_none());
            assert!(front(t, 1 - i, w.vehicle(second).unwrap()) <= 0);
            if held && rear >= common {
                if !partial {
                    partial = true;
                    cold = long_exit::resume(t, &w);
                }
                blocked |= w.latest_conflict_decisions().iter().any(|d| {
                    d.vehicle() == second
                        && d.outcome()
                            == crate::ConflictDecisionOutcome::NoGrant(
                                crate::ConflictNoGrantReason::ConflictOccupied,
                            )
                });
            }
            if !held {
                assert!(tick * STEP <= limit);
                assert_eq!(last, 0);
                let mut before = matrix::resume_input(&previous, input(t, profiles(), 3));
                before.step(TickInput::new(STEP)).unwrap();
                matrix::equal(&w, &before);
                released = Some(tick);
                cold = long_exit::resume(t, &w);
            }
        } else if granted.is_none() && w.conflict_reservation(second).is_some() {
            granted = Some(tick);
        }
        previous = saved;
        if drained(&w) {
            let case = topology(t);
            eprintln!(
                "{case} straight={straight} room={room} lead={i} partial={partial} blocked={blocked} release={released:?} grant={granted:?} drained={tick}"
            );
            assert_eq!(partial, common < clear);
            if common < clear {
                assert!(blocked);
            }
            assert!(granted.unwrap() > released.unwrap());
            assert!(drained(&cold));
            return;
        }
    }
    panic!("two approaches never drained")
}

pub(super) fn rejected(t: &Trial) {
    assert!(matches!(
        audited(input(t, profiles(), 1)),
        Err(ClearanceError::Missing { .. })
    ));
}

#[test]
fn a_shared_first_hop_with_separate_exits_is_not_an_immediate_split() {
    let j = timed(junction_with_split(false, 2_000), ROOM);
    let t = compile(&j);
    assert_eq!(
        t.paths()[0].maneuver_edges()[1],
        t.paths()[1].maneuver_edges()[1]
    );
    assert!(t.paths().iter().all(|p| p.clear_mm >= p.exit_mm));
    rejected(&t);
}

pub(super) fn parked_branch(j: &Junction, exit: usize) -> Junction {
    let mut parked = j.clone();
    let z = j.roads[exit].boundary_mm[1];
    parked.accesses.push(turn::Access {
        parking: true,
        sides: vec![(exit, 15_000, 19_000)],
        trace: Rectangle {
            min: [-49_000, z - 200],
            max: [-45_000, z + 200],
        },
    });
    let p = turn::ParkingPoint {
        access: 0,
        front_mm: 19_000,
    };
    parked.parking = Some(turn::ParkingPool {
        capacity: 1,
        entries: vec![p],
        exits: vec![p],
    });
    parked
}

/// 路径、保护或通行段身份改变时，不得因取消时间门槛而绕过在途冲突复核。
pub(super) fn reject_changed_conflicts(w: &mut TrafficWorld, t: &Trial, bad: &Trial) {
    rejected(bad);
    let before = w.capture_snapshot().unwrap();
    let binding = w.world_binding();
    let events = w.latest_transition_events().to_vec();
    let diff = bad.diff_from(t).unwrap();
    assert!(matches!(
        revisions::prepare_input(w, input(bad, profiles(), 1), &diff),
        Err(crate::CutoverError::ConflictRevalidationFailed)
    ));
    assert_eq!(before, w.capture_snapshot().unwrap());
    assert_eq!(w.world_binding(), binding);
    assert_eq!(w.latest_transition_events(), events);
}

pub(super) fn audit_switch(w: &mut TrafficWorld, t: &Trial, bad: &Trial) {
    let before = w.capture_snapshot().unwrap();
    let binding = w.world_binding();
    let events = w.latest_transition_events().to_vec();
    let cursor = w.event_cursor();
    rejected(bad);
    let diff = bad.diff_from(t).unwrap();
    let mut branch = matrix::resume(t, &before);
    let tx = revisions::prepare_input(&mut branch, input(bad, profiles(), 1), &diff).unwrap();
    let _events = tx.commit(&mut branch).unwrap();
    let after = branch.capture_snapshot().unwrap();
    assert!(matches!(
        branch.verify_clearance_timing(),
        Err(ClearanceError::Missing { .. })
    ));
    assert_eq!(branch.capture_snapshot().unwrap(), after);
    assert_eq!(
        branch.state.conflict_read().duties().len(),
        w.state.conflict_read().duties().len()
    );
    assert_eq!(before, w.capture_snapshot().unwrap());
    assert_eq!(w.world_binding(), binding);
    assert_eq!(w.event_cursor(), cursor);
    assert_eq!(w.latest_transition_events(), events);
}

#[test]
fn a_change_on_either_exit_rechecks_both_branches() {
    for swap in [false, true] {
        let mut j = junction_with_split(false, 0);
        if swap {
            j.paths.swap(0, 1);
        }
        let j = timed(j, ROOM);
        let t = compile(&j);
        let mut w = audited(input(&t, profiles(), 1)).unwrap();
        long_exit::populate(&mut w, &t, 0, 0, 1_000);
        w.step(TickInput::new(STEP)).unwrap();
        let owner = owner(&w);
        let original = w.state.clearance_windows(owner).unwrap().original;
        assert_eq!(w.state.conflict_read().duties().len(), 2);
        for exit in [1, 2] {
            let parked = parked_branch(&j, exit);
            let bad = compile(&parked);
            assert_eq!(bad.paths(), t.paths());
            assert_eq!(bad.zones(), t.zones());
            assert_eq!(bad.signal(), t.signal());
            audit_switch(&mut w, &t, &bad);
        }
        let mut last = long_exit::rank(&w, &t, 0);
        let mut source = t;
        for duration in [120_100, 120_200] {
            let mut edited = j.clone();
            edited.signal.as_mut().unwrap().controllers[0].phases_ms[0] = duration;
            let target = compile(&edited);
            let diff = target.diff_from(&source).unwrap();
            let mut tx =
                revisions::prepare_input(&mut w, input(&target, profiles(), 1), &diff).unwrap();
            w.step(TickInput::new(STEP)).unwrap();
            tx.pump(&mut w).unwrap();
            let _events = tx.commit(&mut w).unwrap();
            let cold = long_exit::resume(&target, &w);
            let now = long_exit::rank(&w, &target, 0);
            assert!(now > 0 && now < last);
            assert_eq!(long_exit::rank(&cold, &target, 0), now);
            assert_eq!(w.state.clearance_windows(owner).unwrap().original, original);
            source = target;
            last = now;
        }
        let mut cold = long_exit::resume(&source, &w);
        for tick in 4..=500 {
            w.step(TickInput::new(STEP)).unwrap();
            cold.step(TickInput::new(STEP)).unwrap();
            matrix::equal(&w, &cold);
            let now = long_exit::rank(&w, &source, 0);
            assert!(now < last || last == 0 && now == 0);
            last = now;
            if drained(&w) {
                assert!(drained(&cold));
                eprintln!("split swap={swap} switched twice drained={tick}");
                break;
            }
        }
        assert!(drained(&w));
    }
}

#[test]
fn repeated_insertions_on_the_other_branch_do_not_restart_the_bound() {
    let t = compile(&timed(junction_with_split(false, 0), ROOM));
    for i in [0, 1] {
        let mut w = audited(input(&t, profiles(), 1)).unwrap();
        let routes = long_exit::populate(&mut w, &t, i, 0, 1_000);
        w.step(TickInput::new(STEP)).unwrap();
        let p = &t.paths()[1 - i];
        let target = p.clear_mm + LENGTH;
        let mut last = long_exit::rank(&w, &t, i);
        let before = w.capture_snapshot().unwrap();
        assert!(matches!(
            w.spawn_vehicle(at(p, routes[1 - i], target - 1, 0)),
            Err(SpawnError::ConflictAuthorityRequired)
        ));
        assert_eq!(before, w.capture_snapshot().unwrap());
        w.spawn_vehicle(at(p, routes[1 - i], target, 0)).unwrap();
        assert_eq!(long_exit::rank(&w, &t, i), last);
        let mut cold = long_exit::resume(&t, &w);
        for tick in 2..=600 {
            w.step(TickInput::new(STEP)).unwrap();
            cold.step(TickInput::new(STEP)).unwrap();
            matrix::equal(&w, &cold);
            let now = long_exit::rank(&w, &t, i);
            if last > 0 {
                assert!(now < last);
            }
            if now > 0 {
                for world in [&mut w, &mut cold] {
                    replace_last(world, p, target);
                    assert_eq!(long_exit::rank(world, &t, i), now);
                }
            } else if last > 0 {
                eprintln!("split replace lead={i} release={tick}");
                cold = long_exit::resume(&t, &w);
            }
            last = now;
            if drained(&w) {
                break;
            }
        }
        assert!(drained(&w) && drained(&cold));
    }
}
