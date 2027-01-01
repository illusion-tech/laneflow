//! 在同一最终路网中回到原来的门，替换其中一次行驶的走法。
use super::*;

fn alternatives() -> Junction {
    let mut j = circuit();
    j.paths.push(Movement {
        shape: Shape::OrdinaryRight {
            radius_mm: 16_000,
            transition_mm: 4_000,
        },
        ..j.paths[0]
    });
    j.roads.push(road(20, [-30_000, 6_000], Heading::West));
    j.paths.push(Movement {
        exit: 16,
        ..j.paths[0]
    });
    // 先从路网外驶入 D，避免从 D → A 的共享边起点出发时车尾缺少来路。
    j.roads.push(Road {
        junction: 4,
        ..road(21, [0, -150_000], Heading::North)
    });
    j.paths.push(Movement {
        entry: 17,
        exit: 13,
        ..j.paths[1]
    });
    j
}

#[test]
fn upstream_braking_uses_the_current_visit_on_both_laps() {
    let mut j = alternatives();
    // 让 D → A 的最后 36 m 成为进口，其余 24 m 是两种走法的共同上游。
    j.roads[2].corridor = j.roads[0].corridor;
    let t = compile(&j);
    let mut car = test_profiles::car("car", "motor");
    car.iidm.comfortable_deceleration_meters_per_second_squared = 1.;
    car.iidm.emergency_deceleration_meters_per_second_squared = 2.;
    let fleet = test_profiles::compile(MODULE, &[car]);
    for first in [0, 8] {
        for visit in [1, 5] {
            let mut w = TrafficWorld::install(input(&t, fleet.clone(), 1)).unwrap();
            let last = 8 - first;
            let mut path = Route::through(&t, [10, first, 2, 4, 6, last]);
            path.trim_exit(&t, last);
            let mut plain = Route::through(&t, [10, 8, 2, 4, 6, 8]);
            plain.trim_exit(&t, 8);
            let a = w.register_route(path.input(&w)).unwrap();
            let b = w.register_route(plain.input(&w)).unwrap();
            let i = path.gates[visit].0;
            let k = plain.gates[visit].0;
            let previous = plain.stations[k] - plain.stations[k - 1];
            assert_eq!(previous, 24_000);
            let at = |route, edge, progress, speed| {
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(0),
                    route,
                    edge as u32,
                    progress,
                    speed,
                )
            };
            // 前车车尾在进口前 2.5 m。后车到进口还有 5.5 m，停车需要 6.25 m。
            let leader = w.spawn_vehicle(at(a, i, 2_000, 4_000)).unwrap();
            let candidate = at(b, k - 1, 18_500, 5_000);
            let saved = w.capture_snapshot().unwrap();
            let actual = w.spawn_vehicle(candidate);
            if (if visit == 1 { first } else { last }) == 0 {
                assert_eq!(actual, Err(crate::SpawnError::UnsafeLeader { leader }));
                assert_eq!(w.capture_snapshot().unwrap(), saved);
                w.spawn_vehicle(at(b, k - 1, 18_500, 4_500)).unwrap();
            } else {
                actual.unwrap();
            }
            w.step(TickInput::new(STEP)).unwrap();
            w.capture_snapshot().unwrap();
        }
    }
}

#[test]
fn ordinary_choice_is_local_to_the_requested_visit_and_exact_exit() {
    use crate::RouteDisplayPreference::{PreferOrdinary, ShowAll};
    let t = compile(&alternatives());
    let mut w = TrafficWorld::install(input(&t, profiles(), 1)).unwrap();
    let visits = [
        [10, 0, 2, 4, 6, 0],
        [10, 8, 2, 4, 6, 0],
        [10, 0, 2, 4, 6, 8],
        [10, 8, 2, 4, 6, 8],
        [10, 0, 2, 4, 6, 9],
        [10, 8, 2, 4, 6, 9],
    ];
    let short = [0, 8].map(|first| {
        let mut r = Route::through(&t, [first, 2, 4, 6, 0]);
        r.trim_exit(&t, 0);
        w.register_route(r.input(&w)).unwrap()
    });
    let choices = visits.map(|trace| {
        let mut route = Route::through(&t, trace);
        if trace[5] != 9 {
            route.trim_exit(&t, trace[5]);
        }
        let r = w.register_route(route.input(&w)).unwrap();
        (route, r)
    });
    let old = choices[0].1;
    let pref = PreferOrdinary {
        profile: VehicleProfileOrdinal::from_raw(0),
        parking: None,
        handoffs: &[],
    };
    let saved = w.capture_snapshot().unwrap();
    let cursor = w.event_cursor();
    for (index, (route, handle)) in choices.iter().enumerate() {
        for n in [1, 5] {
            let entry = choices[0].0.gates[n].0 as u32;
            assert!(!w.can_hide_borrowed_route(old, *handle, entry, ShowAll));
            assert_eq!(
                w.can_hide_borrowed_route(old, *handle, entry, pref),
                matches!((index, n), (1, 1) | (2, 5)),
                "route {index} gate {n}"
            );
            assert!(!w.can_hide_borrowed_route(*handle, old, route.gates[n].0 as u32, pref));
        }
    }
    // 第 2 次过 A 的另一出口只保留借道。不能用相同来路和第一跳替代出口身份。
    assert!(!w.can_hide_borrowed_route(
        choices[4].1,
        choices[2].1,
        choices[4].0.gates[5].0 as u32,
        pref
    ));
    assert!(w.can_hide_borrowed_route(
        choices[4].1,
        choices[5].1,
        choices[4].0.gates[1].0 as u32,
        pref
    ));
    assert!(!w.can_hide_borrowed_route(short[0], short[1], 0, pref));
    for r in short {
        let attempted = w.spawn_vehicle(
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), r, 0, 0, 0)
                .with_open_entrance(),
        );
        assert!(
            matches!(
                attempted,
                Err(crate::SpawnError::VehicleDesign(
                    crate::VehicleDesignError::MissingApproach(_)
                ))
            ),
            "{attempted:?}"
        );
    }
    assert_eq!(saved, w.capture_snapshot().unwrap());
    assert_eq!(cursor, w.event_cursor());
    for (i, (route, handle)) in choices.iter().enumerate() {
        let mut world = matrix::resume(&t, &saved);
        let car = spawn(&mut world, *handle, 0, 32_000, 3_000);
        let mut cold = matrix::resume(&t, &world.capture_snapshot().unwrap());
        let mut held = None;
        let mut seen = vec![];
        for tick in 1..=2_500 {
            world.step(TickInput::new(STEP)).unwrap();
            cold.step(TickInput::new(STEP)).unwrap();
            let snap = matrix::equal(&world, &cold);
            let v = world.vehicle(car).unwrap();
            let head = route.head(v);
            let expected = route
                .gates
                .iter()
                .enumerate()
                .position(|(n, &(entry, at))| {
                    v.route_edge_index() as usize > entry
                        && head - 4_500 < at + t.paths()[visits[i][n]].clear_mm
                });
            let reservation = world.conflict_reservation(car);
            assert_eq!(
                reservation.map(|r| r.maneuver_occurrence_index() as usize),
                expected
            );
            if expected != held {
                if let Some(n) = expected {
                    assert_eq!(
                        reservation.unwrap().admission_gate_hop() as usize,
                        route.gates[n].0
                    );
                    seen.push(visits[i][n]);
                }
                cold = matrix::resume(&t, &snap);
            }
            held = expected;
            if v.status() == VehicleStatus::Completed {
                assert_eq!(seen, visits[i]);
                assert!(
                    world
                        .state
                        .conflict_read()
                        .committed_reservations()
                        .is_empty()
                );
                assert!(world.state.conflict_read().duties().is_empty());
                eprintln!("选路 走法 {seen:?} 排空 {tick} 拍");
                break;
            }
        }
        assert_eq!(
            world.vehicle(car).unwrap().status(),
            VehicleStatus::Completed
        );
    }
}

// 两路口共用 28 m 连接道路。让 A 的最后一处冲突一直伸到出口后 23,501 mm。
fn tight(link: u32) -> Junction {
    use Heading::*;
    let mut j = junction();
    j.pavement.min = [-250_000; 2];
    for i in [2, 3] {
        j.roads[i].boundary_mm[0] = -50_000;
    }
    j.roads[1].outside_mm = link;
    j.roads[1].reserve_mm = 0;
    let branch = |c, p, h| Road {
        junction: 2,
        ..road(c, p, h)
    };
    j.roads.extend([
        Road {
            outside_mm: link,
            reserve_mm: 0,
            ..branch(2, [-30_000 - link as i32, 0], West)
        },
        branch(4, [-150_000, 0], West),
        branch(5, [-120_000, -30_000], North),
        branch(6, [-120_000, 30_000], North),
    ]);
    j.connections.push(Connection { exit: 1, entry: 4 });
    j.paths.extend([
        Movement {
            entry: 4,
            exit: 5,
            ..j.paths[1]
        },
        Movement {
            entry: 6,
            exit: 7,
            ..j.paths[1]
        },
    ]);
    j.design.default_vehicle.front_mm = 3_800;
    j.design.default_vehicle.length_mm = 4_499;
    for m in &mut j.paths {
        m.vehicle = j.design.default_vehicle;
    }
    j
}

#[test]
fn last_millimetre_before_the_next_gate_includes_the_actual_car() {
    let check = CompileProfile::single_network_1m_stable_entities();
    assert!(matches!(
        turn::verify(&[tight(27_999)], &check, u64::MAX),
        Err(turn::Failure::GateSpace([0, 2], [1, 4], 1))
    ));
    let t = compile(&tight(28_000));
    let a = &t.paths()[0];
    let b = &t.paths()[2];
    let end = *a.stations_mm.last().unwrap();
    assert_eq!(end, a.clear_mm + 4_499);
    assert_eq!(end, a.exit_mm + 28_000);
    assert_eq!(a.route_edges().last(), b.route_edges().first());
    let mut car = test_profiles::car("exact", "motor");
    car.iidm.length_meters = 4.499;
    let set = test_profiles::compile(MODULE, &[car]);
    assert_eq!(set.profiles()[0].length_mm(), 4_499);
    let mut w = TrafficWorld::install(input(&t, set.clone(), 1)).unwrap();
    let edges = a
        .route_edges()
        .iter()
        .chain(b.route_edges().iter().skip(1))
        .map(|&edge| w.revision().identity().ordinal(edge).unwrap())
        .collect::<Vec<_>>();
    let route = w.register_route(RouteRegisterInput::new(edges)).unwrap();
    // 第一次清空时让车头恰好落在 B 门，保留到达门线前后两份冷恢复。
    let start = -(-end).rem_euclid(500);
    let h = w
        .spawn_vehicle(boundaries::at(a, route, start, 5_000))
        .unwrap();
    let mut cold = matrix::resume_with(&t, &w.capture_snapshot().unwrap(), set.clone());
    let mut had_first = false;
    let mut release = None;
    let mut passed_second = false;
    for tick in 1..=700 {
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        let snap = matrix::equal(&w, &cold);
        let v = w.vehicle(h).unwrap();
        let hop = v.route_edge_index() as usize;
        let claim = w.conflict_reservation(h);
        let head = if hop < a.route_edges().len() {
            front(&t, 0, v)
        } else {
            end + b.stations_mm[hop + 1 - a.route_edges().len()] + i64::from(v.progress_mm())
        };
        let holds_a = claim.is_some_and(|r| r.maneuver_occurrence_index() == 0);
        if had_first && !holds_a && release.is_none() {
            assert_eq!((head, v.carry_um()), (end, 0));
            release = Some(tick);
            cold = matrix::resume_with(&t, &snap, set.clone());
        }
        if hop < a.route_edges().len() {
            assert_eq!(holds_a, expects_reservation(a, v, 0, 4_499));
            had_first |= holds_a;
            if head == end - 500 {
                assert!(holds_a);
                cold = matrix::resume_with(&t, &snap, set.clone());
            }
        } else {
            assert!(release.is_some());
            assert_eq!(
                claim.map(|c| c.maneuver_occurrence_index()),
                expects_reservation(b, v, a.route_edges().len() - 1, 4_499).then_some(1)
            );
            passed_second = true;
        }
        if v.status() == VehicleStatus::Completed {
            assert!(passed_second);
            assert_eq!(release, Some((end - start) / 500));
            assert!(w.state.conflict_read().committed_reservations().is_empty());
            assert!(w.state.conflict_read().duties().is_empty());
            eprintln!(
                "两门净空 {end} mm 清空点 {} mm 实车长 4499 mm 取等释放 {release:?} 完成 {tick} 拍",
                a.clear_mm
            );
            return;
        }
    }
    panic!("no downstream discharge")
}
