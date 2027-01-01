//! A1 的三条走法必须来自同一份最终几何。门前净距按车辆次序核对，门后独立查冲突区。
use super::*;

#[path = "shared_entry/approach.rs"]
mod approach;

pub(super) fn opposing() -> Junction {
    let mut j = junction();
    j.roads[2] = road(3, [-10_000, 30_000], Heading::South);
    j.roads[3] = road(1, [-10_000, -36_000], Heading::South);
    j.roads.push(road(4, [0, 30_000], Heading::North));
    j.paths.push(Movement {
        entry: 0,
        exit: 4,
        ..j.paths[1]
    });
    j
}

#[test]
fn staggered_gate_is_recompiled_with_the_shared_straight_path() {
    let j = opposing();
    let mut close = j.clone();
    close.roads[2].boundary_mm[1] = 2_000;
    let profile = CompileProfile::single_network_1m_stable_entities();
    let Err(turn::Failure::Adjust(needs)) =
        turn::verify(std::slice::from_ref(&close), &profile, u64::MAX)
    else {
        panic!("near gate should require setback");
    };
    assert!(needs.iter().any(|n| n.road == 2 && n.bound_mm <= 0));
    let t = turn::verify(&[close, j.clone()], &profile, u64::MAX).unwrap();
    assert_eq!(compile(&j).objects(), t.objects());
    eprintln!("A1 zones={:?}", t.zones());
    for p in t.paths() {
        eprintln!("A1 stations={:?}", p.stations_mm);
    }
    for pair in [[0, 1], [0, 2]] {
        assert!(t.zones().iter().any(|z| z.pair == pair));
    }
    for (paths, starts) in [
        ([0, 1], [27_000, 31_000]),
        ([0, 2], [32_000, 20_000]),
        ([2, 0], [32_000, 20_000]),
    ] {
        matrix::drive(j.clone(), paths, starts);
    }
}

pub(super) fn zero_gap() -> test_profiles::Profiles {
    let mut car = test_profiles::car("car", "motor");
    car.iidm.min_gap_meters = 0.;
    car.iidm.emergency_deceleration_meters_per_second_squared = 6.;
    test_profiles::compile(MODULE, &[car])
}

pub(super) fn assert_gap_work(w: &TrafficWorld, expected: (usize, usize)) {
    use crate::kernel::design_vehicle::take_gap_work;

    take_gap_work();
    let saved = w.capture_snapshot().unwrap();
    assert_eq!(take_gap_work(), expected, "捕获");
    let direct = w
        .direct_state_digest(crate::SnapshotDigestLimits::new(1 << 20))
        .unwrap();
    assert_eq!(take_gap_work(), expected, "摘要");
    assert_eq!(direct, crate::deterministic_state_digest(&saved).unwrap());
    w.state.check_migrated_windows().unwrap();
    assert_eq!(take_gap_work(), expected, "换版窗口");
}

#[test]
fn unrelated_traffic_only_adds_leaders_for_affected_followers() {
    let mut j = opposing();
    j.roads[2].outside_mm = 65_000;
    let t = compile(&j);
    for other in [0, 4, 12] {
        let mut w = TrafficWorld::install(input(&t, zero_gap(), 1)).unwrap();
        let routes = register(&mut w, &t);
        for i in 0..other {
            spawn(&mut w, routes[1], 0, 5_000 * (i + 1), 0);
        }
        // 先只有无关直行，再加入借道车和跟在它后面的同进口普通车。
        for affected in 0..=2 {
            if affected == 1 {
                w.spawn_vehicle(gate_car(routes[0], 500, 0)).unwrap();
            } else if affected == 2 {
                w.spawn_vehicle(gate_car(routes[2], 5_001, 0)).unwrap();
            }
            let active = other as usize + affected;
            assert_gap_work(&w, (affected * active, affected * active.saturating_sub(1)));
        }
    }
}

#[test]
fn an_ordinary_follower_that_cannot_stop_before_the_shared_entry_is_checked_early() {
    let t = compile(&opposing());
    let stations = &t.paths()[2].stations_mm;
    let before = u32::try_from(stations[1] - stations[0] - 1).unwrap();
    for (speed, expected) in [(0, (2, 1)), (173, (4, 2))] {
        let mut w = TrafficWorld::install(input(&t, zero_gap(), 1)).unwrap();
        let routes = register(&mut w, &t);
        w.spawn_vehicle(gate_car(routes[0], 500, 0)).unwrap();
        spawn(&mut w, routes[2], 0, before, speed);
        assert_gap_work(&w, expected);
    }
}

#[test]
fn a_straight_follower_uses_the_margin_only_behind_the_borrowed_car() {
    let t = compile(&opposing());
    for front_first in [false, true] {
        for (paths, gap, speed, pass) in [
            ([2, 2], 0, 0, true),
            ([1, 1], 0, 0, true),
            ([0, 2], 0, 0, false),
            ([2, 0], 0, 0, false),
            ([0, 2], 1, 0, true),
            ([2, 0], 1, 0, true),
            ([0, 2], 2, 173, false),
            ([0, 2], 3, 173, false),
            ([0, 2], 4, 173, true),
        ] {
            let mut w = TrafficWorld::install(input_step(&t, zero_gap(), 1, 16)).unwrap();
            let r = register(&mut w, &t);
            let at = |idx: usize| {
                boundaries::at(
                    &t.paths()[paths[idx]],
                    r[paths[idx]],
                    [-750 + gap, -5_250][idx],
                    [0, speed][idx],
                )
            };
            let n = usize::from(!front_first);
            let first = w.spawn_vehicle(at(n)).unwrap();
            let saved = w.capture_snapshot().unwrap();
            let second = w.spawn_vehicle(at(1 - n));
            if !pass {
                let err = if front_first {
                    crate::SpawnError::UnsafeLeader { leader: first }
                } else {
                    crate::SpawnError::UnsafeFollower { follower: first }
                };
                assert_eq!(second, Err(err), "{paths:?} {gap} {speed} {front_first}");
                assert_eq!(w.capture_snapshot().unwrap(), saved);
                continue;
            }
            let mut cars = [first; 2];
            cars[1 - n] = second.unwrap();
            let mut cold = matrix::resume_input(
                &w.capture_snapshot().unwrap(),
                input_step(&t, zero_gap(), 3, 16),
            );
            for _ in 0..64 {
                let rear = front(&t, paths[0], w.vehicle(cars[0]).unwrap()) - 4_500;
                w.step(TickInput::new(16)).unwrap();
                cold.step(TickInput::new(16)).unwrap();
                matrix::equal(&w, &cold);
                if paths[0] != paths[1] {
                    let f = w.vehicle(cars[1]).unwrap();
                    assert!(
                        u64::try_from(rear - front(&t, paths[1], f)).unwrap() * 1_000
                            >= 1_000
                                + u64::from(f.carry_um())
                                + laneflow_motion_kernel::stop_distance_um(f.speed_mm_s(), 6.)
                    );
                }
            }
        }
    }
}

fn gate_car(r: RouteHandle, gap: u32, speed: u32) -> VehicleSpawnInput {
    VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), r, 1, 6_000 - gap, speed)
        .with_open_entrance()
}

#[test]
fn tail_on_the_shared_stop_line_still_counts_and_a_micrometre_matters() {
    let t = compile(&opposing());
    for paths in [[0, 2], [2, 0]] {
        let mut w = TrafficWorld::install(input(&t, zero_gap(), 1)).unwrap();
        let routes = register(&mut w, &t);
        let lead = w
            .spawn_vehicle(gate_car(routes[paths[0]], 0, 5_000))
            .unwrap();
        for _ in 0..9 {
            w.step(TickInput::new(STEP)).unwrap();
        }
        let v = w.vehicle(lead).unwrap();
        assert_eq!(front(&t, paths[0], v), 4_500);
        assert!(w.conflict_reservation(lead).is_some());
        let before = w.capture_snapshot().unwrap();
        assert_eq!(
            w.spawn_vehicle(gate_car(routes[paths[1]], 0, 0)),
            Err(crate::SpawnError::UnsafeLeader { leader: lead })
        );
        assert_eq!(before, w.capture_snapshot().unwrap());
        let follower = w.spawn_vehicle(gate_car(routes[paths[1]], 1, 0)).unwrap();
        let snapshot = w.capture_snapshot().unwrap();
        let mut cold = matrix::resume_with(&t, &snapshot, zero_gap());
        let mut bad = snapshot.clone();
        let tail = bad
            .vehicles
            .iter_mut()
            .find(|v| v.progress_mm == 5_999)
            .unwrap();
        tail.carry_um = 1;
        let x = input(&t, zero_gap(), 3);
        let failed = crate::restore_lfrs(
            &crate::encode_lfrs(&bad),
            x.revision,
            x.profiles,
            x.source,
            x.config,
            x.execution,
            crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
        );
        assert!(matches!(
            failed,
            Err(crate::SnapshotRestoreError::Vehicle {
                error: crate::SpawnError::VehicleDesign(crate::VehicleDesignError::BorrowedGap {
                    gap_mm: 1,
                    carry_um: 1,
                    ..
                }),
                ..
            })
        ));
        assert_eq!(w.capture_snapshot().unwrap(), snapshot);
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        matrix::equal(&w, &cold);
        let v = w.vehicle(follower).unwrap();
        assert_eq!((front(&t, paths[1], v), v.carry_um()), (-1, 0));
        // 前车车尾已过门，普通车允许到停止线；门后仍有预约。
        let mut clear = matrix::resume_with(&t, &before, zero_gap());
        clear.step(TickInput::new(STEP)).unwrap();
        let h = clear.state.committed.live_order[0];
        assert!(front(&t, paths[0], clear.vehicle(h).unwrap()) > 4_500);
        let r = register(&mut clear, &t)[paths[1]];
        clear.spawn_vehicle(gate_car(r, 0, 0)).unwrap();
        assert!(clear.conflict_reservation(h).is_some());
    }
}

#[test]
fn three_cars_use_the_same_final_approach_with_and_without_signals() {
    three_streams(false);
}

#[test]
fn both_outer_swings_stay_reserved_in_three_stream_traffic() {
    three_streams(true);
}

fn three_streams(swing: bool) {
    let (label, arrivals) = if swing {
        (
            "A3",
            [[-1_000, -30_000, -30_000], [-10_000, -6_000, -4_000]],
        )
    } else {
        ("A1", [[-4_000, -5_000, -16_000], [-16_000, -5_000, -4_000]])
    };
    for signal in [false, true] {
        let mut j = if swing {
            matrix::outer_swings()
        } else {
            opposing()
        };
        if signal {
            let mut s = matrix::signal();
            s.path_groups.push((0, 0));
            s.clearance.push(s.clearance[0]);
            j.signal = Some(s);
        }
        let t = compile(&j);
        if signal && !swing {
            // 同进口有分流，不能把直达终点的上界套给它。下方仅做行驶对照。
            assert!(matches!(
                audited(input(&t, profiles(), 1)),
                Err(crate::ClearanceError::Missing { .. })
            ));
        }
        let early = swing.then(|| {
            let zone = |pair| t.zones().iter().find(|z| z.pair == pair).unwrap();
            assert!(zone([0, 1]).end[0] < zone([0, 2]).first[0]);
            assert!(zone([0, 2]).last[1] > t.paths()[2].exit_mm);
            zone([0, 1]).end[0]
        });
        for starts in arrivals {
            let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
            let r = register(&mut w, &t);
            let ids = [0, 1, 2];
            let tracks =
                ids.map(|i| sweep::Track::read(&w.revision(), &t.paths()[i], sweep::SMALL));
            let cars = ids.map(|i| {
                w.spawn_vehicle(boundaries::at(&t.paths()[i], r[i], starts[i], 3_000))
                    .unwrap()
            });
            let mut cold = matrix::resume(&t, &w.capture_snapshot().unwrap());
            let position = |w: &TrafficWorld| {
                ids.map(|i| {
                    let v = w.vehicle(cars[i]).unwrap();
                    front(&t, i, v) * 1_000 + i64::from(v.carry_um())
                })
            };
            let mut crossed = [0; 3];
            let mut released = [0; 3];
            let mut partial = None;
            for tick in 1..=1_500 {
                let old = position(&w);
                let active = cars.map(|h| w.vehicle(h).unwrap().status() == VehicleStatus::Active);
                w.step(TickInput::new(STEP)).unwrap();
                cold.step(TickInput::new(STEP)).unwrap();
                let saved = matrix::equal(&w, &cold);
                let new = position(&w);
                let bands = ids.map(|i| tracks[i].sweep(sweep::SMALL, old[i], new[i]));
                let held = cars.map(|h| w.conflict_reservation(h).is_some());
                for [i, k] in [[0, 1], [0, 2], [1, 2]] {
                    if active[i] && active[k] {
                        assert!(
                            sweep::separated(&bands[i], &bands[k]),
                            "tick {tick} pair {i} {k}"
                        );
                    }
                }
                assert!(!held[0] || (!held[1] && !held[2]));
                for i in ids {
                    assert_eq!(
                        held[i],
                        expects_reservation(&t.paths()[i], w.vehicle(cars[i]).unwrap(), 0, 4_500)
                    );
                    if held[i] && crossed[i] == 0 {
                        crossed[i] = tick;
                    }
                    if !held[i] && crossed[i] > 0 && released[i] == 0 {
                        released[i] = tick;
                    }
                }
                if held[0]
                    && partial.is_none()
                    && early.is_some_and(|c| new[0] >= (c + 4_500) * 1_000)
                {
                    partial = Some(tick);
                }
                if crossed.contains(&tick) || released.contains(&tick) || partial == Some(tick) {
                    cold = matrix::resume(&t, &saved);
                }
                if cars
                    .iter()
                    .all(|&h| w.vehicle(h).unwrap().status() == VehicleStatus::Completed)
                {
                    assert!(w.state.conflict_read().duties().is_empty());
                    assert!(w.state.conflict_read().committed_reservations().is_empty());
                    eprintln!(
                        "{label} signal={signal} starts={starts:?} entered={crossed:?} cleared={released:?} drained={tick} partial={partial:?}"
                    );
                    break;
                }
                assert!(tick < 1_500);
            }
            assert!(
                ids.iter()
                    .all(|&i| crossed[i] > 0 && crossed[i] < released[i])
            );
            if swing {
                let first = partial.unwrap();
                assert!(crossed[0] < first && first < released[0]);
                if starts[0] == -1_000 {
                    assert!(crossed[1] > released[0] && crossed[2] > released[0]);
                } else {
                    assert!(crossed[0] > released[1] && crossed[0] > released[2]);
                }
            }
        }
    }
}

#[test]
fn cutover_and_a_cold_start_preserve_the_entry_rule() {
    let mut j = opposing();
    let a = compile(&j);
    j.gaps_ms[0] += 100;
    let b = compile(&j);
    let mut w = TrafficWorld::install(input(&a, zero_gap(), 1)).unwrap();
    let r = register(&mut w, &a);
    w.spawn_vehicle(gate_car(r[0], 750, 0)).unwrap();
    w.spawn_vehicle(gate_car(r[2], 5_251, 0)).unwrap();
    let mut tx =
        revisions::prepare_input(&mut w, input(&b, zero_gap(), 1), &b.diff_from(&a).unwrap())
            .unwrap();
    w.step(TickInput::new(STEP)).unwrap();
    tx.pump(&mut w).unwrap();
    let _events = tx.commit(&mut w).unwrap();
    let mut cold = matrix::resume_with(&b, &w.capture_snapshot().unwrap(), zero_gap());
    let ids = [
        w.state.committed.live_order[0],
        w.state.committed.live_order[1],
    ];
    let mut held = [false; 2];
    for _ in 0..600 {
        let head = w.vehicle(ids[0]).unwrap();
        let rear = front(&b, 0, head) - 4_500;
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        matrix::equal(&w, &cold);
        if rear <= 0 {
            let f = w.vehicle(ids[1]).unwrap();
            assert!(1_000 * (rear - front(&b, 2, f)) - i64::from(f.carry_um()) >= 1_000);
        }
        for i in [0, 1] {
            held[i] |= w.conflict_reservation(ids[i]).is_some();
        }
        if ids
            .iter()
            .all(|&h| w.vehicle(h).unwrap().status() == VehicleStatus::Completed)
        {
            assert_eq!(held, [true, true]);
            return;
        }
    }
    panic!("shared entry did not drain");
}

#[test]
fn the_ordinary_margin_does_not_follow_a_cleared_turn_down_the_exit() {
    let t = compile(&opposing());
    let mut w = TrafficWorld::install(input(&t, zero_gap(), 1)).unwrap();
    let p = &t.paths()[0];
    let turn = register(&mut w, &t)[0];
    let exit = w
        .revision()
        .identity()
        .ordinal(*p.maneuver_edges().last().unwrap())
        .unwrap();
    let ordinary = w
        .register_route(RouteRegisterInput::new(vec![exit]))
        .unwrap();
    w.spawn_vehicle(boundaries::at(p, turn, p.exit_mm + 14_500, 0))
        .unwrap();
    spawn(&mut w, ordinary, 0, 10_000, 0);
    let mut cold = matrix::resume_with(&t, &w.capture_snapshot().unwrap(), zero_gap());
    for _ in 0..12 {
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        matrix::equal(&w, &cold);
    }
}
