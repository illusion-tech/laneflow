//! 车尾在出口前清空，车头目标落在终端出口边。位置由最终制品逐段读回。
use super::*;

fn crossing_before_exit() -> Junction {
    let mut j = crossing();
    j.roads[1].boundary_mm[0] = -37_000;
    j.roads[3].boundary_mm[1] = 7_000;
    j
}

fn fork(x: i32) -> Junction {
    let mut j = matrix::shared(true);
    j.roads[0].internal_mm = 0;
    for road in &mut j.roads[1..] {
        road.boundary_mm[0] = -x;
        road.internal_mm = 0;
    }
    j
}

const SHORT: i64 = 8_500;
const LONG: i64 = 19_500;

fn with_length(length: i64, include_standard: bool) -> test_profiles::Profiles {
    let mut short = test_profiles::car("short", "motor");
    short.iidm.length_meters = length as f64 / 1_000.;
    let mut vehicles = vec![short];
    if include_standard {
        vehicles.push(test_profiles::car("car", "motor"));
    }
    test_profiles::compile(MODULE, &vehicles)
}

#[test]
fn a_pair_keeps_the_actual_release_point_before_the_exit() {
    for room in [SHORT, LONG] {
        for (j, diff, straight) in [
            (fork(20_000), [499; 2], false),
            (crossing_before_exit(), [4_403, 4_440], true),
        ] {
            let t = compile(&split::timed(j, room));
            for (i, p) in t.paths().iter().enumerate() {
                assert_eq!(p.exit_mm - p.clear_mm, diff[i]);
                assert_eq!(p.stations_mm.last().unwrap() - p.clear_mm - LENGTH, room);
                split::drive(&t, i, room, straight);
            }
        }
    }
}

#[test]
fn the_shortest_profile_must_reach_the_exit_even_if_it_has_not_spawned() {
    for (j, diff) in [
        (crossing_before_exit(), [4_403, 4_440]),
        (fork(24_000), [4_477; 2]),
    ] {
        let t = compile(&split::timed(j, SHORT));
        for (p, d) in t.paths().iter().zip(diff) {
            assert_eq!(p.exit_mm - p.clear_mm, d);
        }
        let shortest = diff[0].max(diff[1]);
        let mut w = TrafficWorld::install(checked(&t, profiles(), 1)).unwrap();
        let route = register(&mut w, &t)[0];
        let holder = spawn(&mut w, route, 0, 36_000, 1_000);
        w.step(TickInput::new(STEP)).unwrap();
        assert!(w.conflict_reservation(holder).is_some());
        let before = w.capture_snapshot().unwrap();
        for offset in [-1, 0, 1] {
            let setup = checked(&t, with_length(shortest + offset, true), 3);
            let result = crate::restore_lfrs(
                &crate::encode_lfrs(&before),
                setup.revision,
                setup.profiles,
                setup.source,
                setup.config,
                setup.execution,
                crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
            );
            eprintln!(
                "shortest={shortest} offset={offset} restore={}",
                result.is_ok()
            );
            if offset < 0 {
                assert!(matches!(
                    result,
                    Err(crate::SnapshotRestoreError::Install(
                        InstallError::Clearance(ClearanceError::Missing { .. })
                    ))
                ));
            } else {
                result.unwrap();
            }
            assert_eq!(before, w.capture_snapshot().unwrap());
        }
    }
}

// 车头目标恰到出口时，授权仍要保护下一条边上的起步间距。
#[test]
fn the_single_claim_checks_insertions_across_the_seam() {
    for (j, i) in [(fork(24_000), 0), (crossing_before_exit(), 1)] {
        let t = compile(&split::timed(j, SHORT));
        let p = &t.paths()[i];
        for offset in [0, 1] {
            let length = p.exit_mm - p.clear_mm + offset;
            let target = p.clear_mm + length;
            let set = with_length(length, false);
            let mut w = TrafficWorld::install(checked(&t, set.clone(), 1)).unwrap();
            let route = register(&mut w, &t)[i];
            let h = spawn(&mut w, route, 0, 36_000, 0);
            w.step(TickInput::new(STEP)).unwrap();
            let claim = w.conflict_reservation(h).unwrap().downstream_target();
            assert_eq!(claim.route_edge_index() as usize, p.route_edges().len() - 1);
            assert_eq!(i64::from(claim.progress_mm()), offset);
            let station = target + length + GAP + 2;
            let before = w.capture_snapshot().unwrap();
            assert_eq!(
                w.spawn_vehicle(at(p, route, station - 1, 0)),
                Err(SpawnError::UnsafeFollower { follower: h })
            );
            assert_eq!(w.capture_snapshot().unwrap(), before);
            w.spawn_vehicle(at(p, route, station, 0)).unwrap();
            let resume = |w: &TrafficWorld| {
                matrix::resume_input(&w.capture_snapshot().unwrap(), checked(&t, set.clone(), 3))
            };
            let mut cold = resume(&w);
            let deadline = w.state.clearance_windows(h).unwrap().original.deadline_ms;
            let mut released = None;
            let mut last = target * 1_000;
            for tick in 2..=4_000 {
                let previous = w.capture_snapshot().unwrap();
                w.step(TickInput::new(STEP)).unwrap();
                cold.step(TickInput::new(STEP)).unwrap();
                matrix::equal(&w, &cold);
                let v = w.vehicle(h).unwrap();
                let left = (target - front(&t, i, v)) * 1_000 - i64::from(v.carry_um());
                let held = w.conflict_reservation(h).is_some();
                assert_eq!(held, left > 0);
                assert_eq!(held, w.state.clearance_windows(h).is_some());
                if held {
                    assert!(left <= last);
                    last = left;
                    for world in [&mut w, &mut cold] {
                        replace_last(world, p, station);
                    }
                } else if released.is_none() {
                    assert!(tick * STEP <= deadline);
                    assert!((1..1_000).contains(&last));
                    assert!(front(&t, i, v) - length < p.exit_mm);
                    let mut replay = matrix::resume_input(&previous, checked(&t, set.clone(), 3));
                    replay.step(TickInput::new(STEP)).unwrap();
                    matrix::equal(&w, &replay);
                    released = Some(tick);
                    cold = resume(&w);
                }
                if drained(&w) {
                    eprintln!(
                        "seam path={i} length={length} offset={offset} last_um={last} released={} drained={tick}",
                        released.unwrap()
                    );
                    break;
                }
            }
            assert!(drained(&w) && drained(&cold));
        }
    }
}

#[test]
fn crossing_the_exit_is_not_itself_a_release_or_an_authority() {
    let t = compile(&split::timed(fork(20_000), SHORT));
    let p = &t.paths()[0];
    let mut w = TrafficWorld::install(checked(&t, profiles(), 1)).unwrap();
    let route = register(&mut w, &t)[0];
    let mut edges = p
        .route_edges()
        .iter()
        .map(|&id| w.revision().identity().ordinal(id).unwrap())
        .collect::<Vec<_>>();
    let exit = edges.pop().unwrap();
    assert_eq!(
        w.register_route(RouteRegisterInput::new(edges)),
        Err(crate::RouteError::ManeuverMismatch)
    );
    let cropped = w
        .register_route(RouteRegisterInput::new(vec![exit]))
        .unwrap();
    let target = p.clear_mm + LENGTH;
    assert_eq!(target - p.exit_mm, 4_001);
    for front in [p.exit_mm - 1, p.exit_mm, p.exit_mm + 1, target - 1] {
        let before = w.capture_snapshot().unwrap();
        assert_eq!(
            w.spawn_vehicle(at(p, route, front, 0)),
            Err(SpawnError::ConflictAuthorityRequired)
        );
        assert_eq!(before, w.capture_snapshot().unwrap());
    }
    for front in [target, target + 1] {
        let before = w.capture_snapshot().unwrap();
        let trimmed = VehicleSpawnInput::new(
            VehicleProfileOrdinal::from_raw(0),
            cropped,
            0,
            (front - p.exit_mm) as u32,
            0,
        )
        .with_open_entrance();
        assert!(matches!(
            w.spawn_vehicle(trimmed),
            Err(SpawnError::VehicleDesign(
                crate::VehicleDesignError::MissingApproach(_)
            ))
        ));
        assert_eq!(before, w.capture_snapshot().unwrap());
        let h = w.spawn_vehicle(at(p, route, front, 0)).unwrap();
        assert!(w.conflict_reservation(h).is_none());
        let mut cold = long_exit::resume(&t, &w);
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        matrix::equal(&w, &cold);
        w.despawn_vehicle(h).unwrap();
    }
}

#[test]
fn the_actual_target_controls_the_occupied_exit_check() {
    let mut j = crossing_before_exit();
    j.roads[3].outside_mm = 250_000;
    j.pavement.max[1] = 300_000;
    let mut s = matrix::signal();
    s.phases_ms = [100, 100, 20_000];
    for c in &mut s.clearance {
        c.entry_ms = 100;
    }
    j.signal = Some(s);
    let t = compile(&j);
    for p in t.paths() {
        assert!(p.clear_mm < p.exit_mm && p.exit_mm <= p.clear_mm + LENGTH);
    }
    // 隔离试跑也执行两次起步对照，避免整份车型集的动力学检查掩盖此项。
    let mut patient = test_profiles::car("patient", "motor");
    patient.iidm.time_headway_seconds = 60.;
    let set = test_profiles::compile(MODULE, &[patient]);
    let result = TrafficWorld::install(input(&t, set, 1));
    assert!(matches!(
        result,
        Err(InstallError::Clearance(ClearanceError::Progress {
            occupied_exit: true,
            required_mm: 400,
            available_mm,
            ..
        })) if available_mm < 400
    ));
}

// 只移动一侧出口，另一侧仍符合条件时也不能签发整组。
#[test]
fn either_branch_can_invalidate_the_proof_on_cutover() {
    // 两个终端各有自己的走廊，改变一个出口不会给另一路插入额外分段。
    let mut base = fork(24_000);
    base.roads[2].corridor = 3;
    let j = split::timed(base.clone(), LONG);
    let t = compile(&j);
    let mut w = TrafficWorld::install(checked(&t, profiles(), 1)).unwrap();
    long_exit::populate(&mut w, &t, 0, 0, 1_000);
    w.step(TickInput::new(STEP)).unwrap();
    assert_eq!(w.state.conflict_read().duties().len(), 2);
    for i in [0, 1] {
        let mut moved = base.clone();
        moved.roads[moved.paths[i].exit].boundary_mm[0] = -26_000;
        let bad = compile(&split::timed(moved, LONG));
        for (n, p) in bad.paths().iter().enumerate() {
            assert_eq!(p.clear_mm + LENGTH < p.exit_mm, n == i);
            assert_eq!(p.stations_mm.last().unwrap() - p.clear_mm - LENGTH, LONG);
            eprintln!(
                "moved={i} path={n} exit_minus_clear={}",
                p.exit_mm - p.clear_mm
            );
        }
        split::reject_switch(&mut w, &t, &bad);
    }
    let mut cold = long_exit::resume(&t, &w);
    for _ in 0..500 {
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        matrix::equal(&w, &cold);
        if drained(&w) {
            break;
        }
    }
    assert!(drained(&w) && drained(&cold));
    long_exit::check_two_switches(j);
}
