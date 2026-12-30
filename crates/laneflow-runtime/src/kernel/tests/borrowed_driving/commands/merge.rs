//! 两条独立进口经过不同长度的机动，只有汇入后的边和位置可以直接比较。
use super::long_exit::STRIDE;
use super::*;

const SHORT: i64 = 8_500;
const LONG: i64 = 19_500;

fn merged(turns: bool, shared: u32) -> Junction {
    let mut j = if turns {
        matrix::shared(false)
    } else {
        shared_exit::merge()
    };
    j.roads[1].internal_mm = shared;
    j
}

fn third() -> Junction {
    let mut j = shared_exit::merge();
    j.roads.push(road(1, [6_000, -30_000], Heading::North));
    j.paths.push(Movement {
        entry: 3,
        ..j.paths[0]
    });
    j
}

#[test]
fn both_orders_clear_each_gate_before_the_other_crosses() {
    for turns in [false, true] {
        for shared in [0, 2_000] {
            for room in [SHORT, LONG] {
                let t = compile(&split::timed(merged(turns, shared), room));
                let [a, b] = t.paths() else { unreachable!() };
                assert_ne!(a.maneuver_edges()[0], b.maneuver_edges()[0]);
                assert_ne!(a.exit_mm, b.exit_mm);
                let suffix = a
                    .maneuver_edges()
                    .iter()
                    .rev()
                    .zip(b.maneuver_edges().iter().rev())
                    .take_while(|(x, y)| x == y)
                    .count();
                assert_eq!(suffix, 1 + usize::from(shared > 0));
                for p in [a, b] {
                    assert_eq!(p.clear_mm, p.exit_mm);
                    assert_eq!(*p.stations_mm.last().unwrap() - p.clear_mm - LENGTH, room);
                }
                eprintln!("merge turns={turns} shared={shared} room={room}");
                for i in [0, 1] {
                    split::drive(&t, i, room, !turns);
                }
            }
        }
    }
}

#[test]
fn a_third_approach_prevents_binding_and_cutover() {
    for shared in [0, 2_000] {
        let t = compile(&split::timed(merged(false, shared), LONG));
        let mut w = TrafficWorld::install(checked(&t, profiles(), 1)).unwrap();
        long_exit::populate(&mut w, &t, 0, 0, 1000);
        w.step(TickInput::new(STEP)).unwrap();
        assert_eq!(w.state.conflict_read().duties().len(), 2);
        let mut j = third();
        j.roads[1].internal_mm = shared;
        let bad = compile(&split::timed(j, LONG));
        assert_eq!(bad.paths().len(), 3);
        assert!(bad.paths().iter().all(|p| p.clear_mm == p.exit_mm));
        split::reject_switch(&mut w, &t, &bad);
    }
}

// 完整路线与只登记出口的路线都能在这条边上生成。车尾差 1 mm 时各有拒绝依据。
#[test]
fn the_other_approach_and_the_exit_alone_cannot_bypass_clearance() {
    let t = compile(&split::timed(merged(false, 2_000), SHORT));
    check_exit_placements(&t);
}

pub(super) fn check_exit_placements(t: &Trial) {
    for i in [0, 1] {
        for from in [1 - i, 2] {
            let mut w = TrafficWorld::install(checked(t, profiles(), 1)).unwrap();
            let before = shared_exit::lead(&mut w, t, from, LENGTH - 1);
            let saved = w.capture_snapshot().unwrap();
            let result = w.spawn_vehicle(before);
            if from == 2 {
                assert!(
                    matches!(
                        result,
                        Err(SpawnError::VehicleDesign(
                            crate::VehicleDesignError::MissingApproach(_)
                        ))
                    ),
                    "{result:?}"
                );
            } else {
                assert_eq!(result, Err(SpawnError::ConflictAuthorityRequired));
            }
            assert_eq!(w.capture_snapshot().unwrap(), saved);
            let exact = shared_exit::lead(&mut w, t, from, LENGTH);
            let previous = w.spawn_vehicle(exact).unwrap();
            assert!(w.conflict_reservation(previous).is_none());
            w.despawn_vehicle(previous).unwrap();
            let route = register(&mut w, t)[i];
            let h = spawn(&mut w, route, 0, 36_000, 1_000);
            w.step(TickInput::new(STEP)).unwrap();
            assert!(w.conflict_reservation(h).is_some());
            let near = shared_exit::lead(&mut w, t, from, 2 * LENGTH + GAP + 1);
            let saved = w.capture_snapshot().unwrap();
            assert_eq!(
                w.spawn_vehicle(near),
                Err(SpawnError::UnsafeFollower { follower: h })
            );
            assert_eq!(w.capture_snapshot().unwrap(), saved);
            let safe = shared_exit::lead(&mut w, t, from, 2 * LENGTH + GAP + 2);
            w.spawn_vehicle(safe).unwrap();
            let mut cold = long_exit::resume(t, &w);
            long_exit::drain(t, &mut w, &mut cold, i, true);
        }
    }
}

fn unequal_approaches() -> Junction {
    let mut j = merged(false, 2_000);
    j.roads[2].internal_mm = 0;
    split::timed(j, LONG)
}

pub(super) fn queued(t: &Trial, i: usize, trim_first: bool) -> TrafficWorld {
    let mut w = TrafficWorld::install(checked(t, profiles(), 1)).unwrap();
    let route = register(&mut w, t)[i];
    let h = spawn(&mut w, route, 0, 36_000, 1_000);
    let mut from = [1 - i, 2];
    if trim_first {
        from.reverse();
    }
    for (n, src) in from.into_iter().enumerate() {
        let input = shared_exit::lead(&mut w, t, src, LENGTH + (n as i64 + 1) * (LENGTH + GAP));
        w.spawn_vehicle(input).unwrap();
    }
    w.step(TickInput::new(STEP)).unwrap();
    let duties = w.state.conflict_read().duties();
    assert_eq!(duties.len(), 2);
    for (n, duty) in duties.iter().enumerate() {
        assert_eq!(duty.beneficiary, h);
        assert_eq!(duty.vehicle, w.state.committed.live_order[n + 1]);
        let index = if from[n] == 2 {
            0
        } else {
            t.paths()[from[n]].route_edges().len() - 1
        };
        assert_eq!(duty.required.route_edge_index() as usize, index);
        assert_eq!(
            i64::from(duty.required.progress_mm()),
            LENGTH + (n as i64 + 1) * STRIDE
        );
    }
    w
}

// 重用原前车的路线与出口边序号。冷恢复可以另分配句柄，不能借用连续世界的句柄。
fn replace_on_exit(w: &mut TrafficWorld, check_short: bool) {
    let tail = *w.state.committed.live_order.last().unwrap();
    let v = w.vehicle(tail).unwrap();
    let (route, index) = (v.route(), v.route_edge_index());
    let at_exit = |offset: i64| {
        VehicleSpawnInput::new(
            VehicleProfileOrdinal::from_raw(0),
            route,
            index,
            (LENGTH + 2 * STRIDE + offset) as u32,
            0,
        )
        .with_open_entrance()
    };
    w.despawn_vehicle(tail).unwrap();
    if check_short {
        let before = w.capture_snapshot().unwrap();
        let follower = w.state.committed.live_order[1];
        assert_eq!(
            w.spawn_vehicle(at_exit(-1)),
            Err(SpawnError::UnsafeFollower { follower })
        );
        assert_eq!(before, w.capture_snapshot().unwrap());
    }
    w.spawn_vehicle(at_exit(0)).unwrap();
}

#[test]
fn repeated_replacement_uses_each_leaders_own_exit_position() {
    let t = compile(&unequal_approaches());
    assert_ne!(
        t.paths()[0].route_edges().len(),
        t.paths()[1].route_edges().len()
    );
    check_replacements(&t);
}

pub(super) fn check_replacements(t: &Trial) {
    let case = split::topology(t);
    for i in [0, 1] {
        for trim_first in [false, true] {
            let mut w = queued(t, i, trim_first);
            let h = owner(&w);
            let deadline = w.state.clearance_windows(h).unwrap().original.deadline_ms;
            let initial = long_exit::rank(&w, t, i);
            let mut cold = long_exit::resume(t, &w);
            for world in [&mut w, &mut cold] {
                replace_on_exit(world, true);
            }
            matrix::equal_state(&w, &cold);
            let mut last = long_exit::rank(&w, t, i);
            assert!(last < initial);
            assert_eq!(w.state.conflict_read().duties().len(), 1);
            let mut paid = false;
            for tick in 2..=600 {
                w.step(TickInput::new(STEP)).unwrap();
                cold.step(TickInput::new(STEP)).unwrap();
                matrix::equal(&w, &cold);
                let now = long_exit::rank(&w, t, i);
                if last > 0 {
                    assert!(now < last);
                    if !paid && w.state.conflict_read().duties().is_empty() {
                        let first = w.state.committed.live_order[1];
                        assert!(
                            i64::from(w.vehicle(first).unwrap().progress_mm()) >= LENGTH + STRIDE
                        );
                        paid = true;
                        cold = long_exit::resume(t, &w);
                    }
                    if now == 0 {
                        assert!(tick * STEP <= deadline);
                        assert!(
                            front(t, i, w.vehicle(h).unwrap()) - LENGTH >= t.paths()[i].clear_mm
                        );
                        eprintln!("{case} replace lead={i} trim_first={trim_first} release={tick}");
                    } else {
                        for world in [&mut w, &mut cold] {
                            replace_on_exit(world, false);
                            assert_eq!(long_exit::rank(world, t, i), now);
                        }
                    }
                }
                last = now;
                if drained(&w) {
                    break;
                }
            }
            assert!(paid && last == 0 && drained(&w) && drained(&cold));
        }
    }
}

#[test]
fn changing_the_signal_twice_keeps_both_approaches_on_the_earliest_deadline() {
    for trim_first in [false, true] {
        long_exit::check_queued_switches(unequal_approaches(), |t| queued(t, 0, trim_first));
    }
}

#[test]
fn parking_on_either_approach_or_the_shared_exit_prevents_cutover() {
    let j = split::timed(merged(false, 2_000), LONG);
    let t = compile(&j);
    let mut w = queued(&t, 0, true);
    let mut south = j.clone();
    let pool = parking::with_pool();
    south.accesses = pool.accesses;
    south.parking = pool.parking;
    let mut east = south.clone();
    east.accesses[0].sides[0].0 = 2;
    east.accesses[0].trace = Rectangle {
        min: [45_000, -200],
        max: [52_000, 200],
    };
    for parked in [south, east, split::parked_branch(&j, 1)] {
        let bad = compile(&parked);
        assert_eq!(bad.paths(), t.paths());
        assert_eq!(bad.zones(), t.zones());
        assert_eq!(bad.signal(), t.signal());
        split::reject_switch(&mut w, &t, &bad);
    }
}

#[test]
fn another_stream_can_protect_the_exit_beyond_the_merge() {
    let mut j = merged(false, 2_000);
    j.roads.push(road(4, [-30_000, -30_000], Heading::North));
    j.roads.push(road(5, [-30_000, 1_000], Heading::North));
    j.paths.push(Movement {
        entry: 3,
        exit: 4,
        ..junction().paths[1]
    });
    // 调整终点使余长恰好为 LONG 后，出口的离散弦和最后接触点会一起改变。
    let before = compile(&j);
    let t = compile(&split::timed(j, LONG));
    let common = t.zones().iter().find(|z| z.pair == [0, 1]).unwrap();
    for i in [0, 1] {
        let initial = &before.paths()[i];
        assert_eq!(initial.clear_mm - initial.exit_mm, 3_501);
        let p = &t.paths()[i];
        assert_eq!(common.end[i], p.exit_mm);
        assert_eq!(p.clear_mm - p.exit_mm, 3_418);
        assert_eq!(*p.stations_mm.last().unwrap() - p.clear_mm - LENGTH, LONG);
        eprintln!("merge C={} E={}", p.clear_mm, p.exit_mm);
        split::drive(&t, i, LONG, true);
    }
}

#[test]
fn both_approaches_require_their_own_budget_and_the_full_queue_space() {
    check_budget(merged(false, 2_000));
}

pub(super) fn check_budget(junction: Junction) {
    for room in [14_009, 14_010, 19_260, 19_261, 19_514, 19_515] {
        let t = compile(&split::timed(junction.clone(), room));
        let result = TrafficWorld::install(checked(&t, profiles(), 1));
        if (14_010..19_515).contains(&room) {
            result.unwrap();
        } else {
            assert!(
                matches!(result,Err(InstallError::Clearance(ClearanceError::Downstream{available_mm,..})) if available_mm==room as u64)
            );
        }
    }
    let mut j = split::timed(junction, LONG);
    let t = compile(&j);
    for (p, c) in t
        .paths()
        .iter()
        .zip(&mut j.signal.as_mut().unwrap().clearance)
    {
        // 三辆车的目标均在 1 m 以外，按各自进口的实际里程计算损失拍。
        let target = p.clear_mm + LENGTH;
        c.lost_steps = (0..=2)
            .map(|n| 2 * (target + n * STRIDE + 99_000))
            .sum::<i64>() as u32;
        c.clear_ms = 100 * (c.distance_mm + c.lost_steps);
    }
    let t = compile(&j);
    let mut w = queued(&t, 0, false);
    for i in [0, 1] {
        let mut bad = j.clone();
        let c = &mut bad.signal.as_mut().unwrap().clearance[i];
        c.lost_steps -= 1;
        c.clear_ms -= 100;
        split::rejected(&compile(&bad));
        // 仅改变依据不会更换静态修订。再实际延长绿灯，保证切换走到目标绑定。
        bad.signal.as_mut().unwrap().phases_ms[0] += 100;
        split::reject_switch(&mut w, &t, &compile(&bad));
    }
}
