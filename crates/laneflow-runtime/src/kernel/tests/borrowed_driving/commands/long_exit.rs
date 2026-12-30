//! 最终制品中的双前车及命令序列。按限时清空 §4 独立计算目标和逐拍剩余上界。
use super::*;

const STRIDE: i64 = LENGTH + GAP + 5;
const ROOM: i64 = 19_500;

fn junction_with_room(room: i64) -> Junction {
    let mut j = terminal_junction(room);
    let t = compile(&j);
    let s = j.signal.as_mut().unwrap();
    s.phases_ms[0] = 120_000;
    for (p, c) in t.paths().iter().zip(&mut s.clearance) {
        let target = p.clear_mm + LENGTH;
        let losses = (0..=room / STRIDE)
            .map(|i| 2 * q((target + i * STRIDE) as u64 * 1_000))
            .sum::<u64>();
        c.lost_steps = losses.try_into().unwrap();
        c.clear_ms = 100 * (c.distance_mm + c.lost_steps);
        s.phases_ms[2] = s.phases_ms[2].max(c.clear_ms);
    }
    j
}

fn q(um: u64) -> u64 {
    um.min(1_000_000).div_ceil(10) + um.saturating_sub(1_000_000).div_ceil(1_000)
}

fn rank(w: &TrafficWorld, t: &Trial, i: usize) -> u64 {
    let owner = owner(w);
    if w.conflict_reservation(owner).is_none() {
        return 0;
    }
    let p = &t.paths()[i];
    let target = p.clear_mm + LENGTH;
    let mut total = 0;
    let mut stopped = false;
    let mut add = |h: VehicleHandle, pos: i64| {
        let v = w.vehicle(h).unwrap();
        let d = 1_000 * (pos - front(t, i, v)) - i64::from(v.carry_um());
        assert!(d > 0);
        total += 2 * q(d as u64);
        stopped = v.speed_mm_s() == 0;
    };
    add(owner, target);
    for duty in w.state.conflict_read().duties() {
        assert_eq!(duty.beneficiary, owner);
        let point = duty.required;
        let pos = p.stations_mm[point.route_edge_index() as usize] + i64::from(point.progress_mm());
        assert!([target + STRIDE, target + 2 * STRIDE].contains(&pos));
        add(duty.vehicle, pos);
    }
    total - u64::from(stopped)
}

#[test]
fn all_possible_members_and_the_last_loss_tick_are_counted() {
    for room in [19_260, 19_261, 19_500, 19_514, 19_515] {
        let t = compile(&junction_with_room(room));
        let result = TrafficWorld::install(checked(&t, profiles(), 1));
        if (19_261..19_515).contains(&room) {
            result.unwrap();
        } else {
            assert!(
                matches!(result,Err(InstallError::Clearance(ClearanceError::Downstream{available_mm,..})) if available_mm==room as u64)
            );
        }
    }
    for i in [0, 1] {
        let mut j = junction_with_room(ROOM);
        let mut short = j.clone();
        short.signal.as_mut().unwrap().clearance[i].clear_ms -= 1;
        let limits = CompileProfile::single_network_1m_stable_entities();
        assert!(matches!(
            turn::verify(&[short], &limits, u64::MAX),
            Err(turn::Failure::Timing(path, 1)) if path == i
        ));
        let c = &mut j.signal.as_mut().unwrap().clearance[i];
        c.lost_steps -= 1;
        c.clear_ms -= 100;
        assert!(matches!(
            TrafficWorld::install(checked(&compile(&j), profiles(), 1)),
            Err(InstallError::Clearance(ClearanceError::Missing { .. }))
        ));
    }
}

#[test]
fn a_new_profile_can_make_a_third_leader_possible_before_it_drives() {
    let t = compile(&junction_with_room(ROOM));
    // 最短车自己申请时余长还要增加。4,497 mm 时 19,503 < 3 × 6,502，
    // 4,496 mm 时 19,504 >= 3 × 6,501。另单独改变最小车距。
    for (length, gap, allowed) in [
        (4_497, 2_000, true),
        (4_496, 2_000, false),
        (4_500, 1_996, true),
        (4_500, 1_995, false),
    ] {
        let mut car = test_profiles::car("second", "motor");
        car.iidm.length_meters = f64::from(length) / 1_000.;
        car.iidm.min_gap_meters = f64::from(gap) / 1_000.;
        let fleet = test_profiles::compile(MODULE, &[car, test_profiles::car("car", "motor")]);
        let result = TrafficWorld::install(checked(&t, fleet, 1));
        if allowed {
            result.unwrap();
        } else {
            assert!(matches!(
                result,
                Err(InstallError::Clearance(ClearanceError::Downstream { .. }))
            ));
        }
    }
}

fn start(t: &Trial, i: usize, extra: i64, speed: u32) -> TrafficWorld {
    let p = &t.paths()[i];
    let mut w = TrafficWorld::install(checked(t, profiles(), 1)).unwrap();
    let r = register(&mut w, t)[i];
    spawn(&mut w, r, 0, 36_000, speed);
    let station = p.clear_mm + 2 * LENGTH + GAP + extra;
    for pos in [station, station + LENGTH + GAP] {
        w.spawn_vehicle(at(p, r, pos, 0)).unwrap();
    }
    w
}

fn resume(t: &Trial, w: &TrafficWorld) -> TrafficWorld {
    matrix::resume_input(&w.capture_snapshot().unwrap(), checked(t, profiles(), 3))
}

#[test]
fn stationary_first_leader_must_leave_room_to_start_independently() {
    let t = compile(&junction_with_room(ROOM));
    for i in [0, 1] {
        for extra in [0, 1, 2, 3] {
            let mut w = start(&t, i, extra, 0);
            let mut cold = resume(&t, &w);
            let p = &t.paths()[i];
            let wall = p.clear_mm + 3 * LENGTH + 2 * GAP + extra;
            let h = owner(&w);
            let mut held = 0;
            for tick in 1..=450 {
                w.step(TickInput::new(STEP)).unwrap();
                cold.step(TickInput::new(STEP)).unwrap();
                matrix::equal(&w, &cold);
                let now = rank(&w, &t, i);
                if extra < 2 {
                    assert_eq!(w.vehicle(h).unwrap().route_edge_index(), 0);
                    assert!(w.state.clearance_windows(h).is_none());
                } else if tick == 1 {
                    assert!(now > 0);
                    assert!(w.state.clearance_windows(h).is_some());
                } else {
                    assert!(now < held);
                    if now == 0 {
                        assert!(front(&t, i, w.vehicle(h).unwrap()) >= p.clear_mm + LENGTH);
                        eprintln!("single path={i} extra={extra} release={tick}");
                        break;
                    }
                }
                assert!(w.state.conflict_read().duties().is_empty());
                held = now;
                for world in [&mut w, &mut cold] {
                    replace_last(world, p, wall);
                }
                assert_eq!(now, rank(&w, &t, i));
                if tick == 100 {
                    cold = resume(&t, &w);
                }
            }
            assert!(w.conflict_reservation(h).is_none());
            drain(&t, &mut w, &mut cold, i, extra < 2);
        }
    }
}

fn drain(
    t: &Trial,
    w: &mut TrafficWorld,
    cold: &mut TrafficWorld,
    i: usize,
    expect_crossing: bool,
) {
    let mut crossed = false;
    for _ in 0..800 {
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        matrix::equal(w, cold);
        crossed |= w.state.clearance_windows(owner(w)).is_some();
        if drained(w) {
            assert_eq!(crossed, expect_crossing);
            assert!(front(t, i, w.vehicle(owner(w)).unwrap()) >= t.paths()[i].clear_mm + LENGTH);
            return;
        }
    }
    panic!("terminal queue did not drain");
}

#[test]
fn removing_the_second_leader_cannot_reset_the_first_leaders_obligation() {
    let t = compile(&junction_with_room(ROOM));
    for i in [0, 1] {
        let p = &t.paths()[i];
        let target = p.clear_mm + LENGTH;
        let first = target + STRIDE;
        let second = first + STRIDE;
        // 前保险杠已到门，初速非零。不能停只豁免链外成员的 3 秒筛选。
        let mut w = start(&t, i, 0, 1_000);
        w.step(TickInput::new(STEP)).unwrap();
        let h = owner(&w);
        let route = w.vehicle(h).unwrap().route();
        let deadline = w.state.clearance_windows(h).unwrap().original.deadline_ms;
        let [a, b] = w.state.conflict_read().duties() else {
            panic!("expected two duties")
        };
        let (a, b) = (*a, *b);
        for (d, want) in [(a, first), (b, second)] {
            assert_eq!(d.beneficiary, h);
            assert_eq!(
                p.stations_mm[d.required.route_edge_index() as usize]
                    + i64::from(d.required.progress_mm()),
                want
            );
        }
        let initial = rank(&w, &t, i);
        assert!(initial <= u64::from(t.signal().unwrap().clearance[i].lost_steps));
        // 删除中间车不能把后一项目标缩短。
        let mut mid = resume(&t, &w);
        let remove = mid.state.committed.live_order[1];
        mid.despawn_vehicle(remove).unwrap();
        let [remaining] = mid.state.conflict_read().duties() else {
            panic!("lost the second target")
        };
        assert_eq!(remaining.required, b.required);
        assert!(rank(&mid, &t, i) < initial);
        let mut other = resume(&t, &mid);
        drain(&t, &mut mid, &mut other, i, true);

        w.despawn_vehicle(b.vehicle).unwrap();
        assert_eq!(w.state.conflict_read().duties(), &[a]);
        let after_remove = rank(&w, &t, i);
        assert!(after_remove < initial);
        let mut cold = resume(&t, &w);
        for world in [&mut w, &mut cold] {
            let r = world.vehicle(owner(world)).unwrap().route();
            let leader = world.state.committed.live_order[1];
            for short in [10, 1] {
                let before = world.capture_snapshot().unwrap();
                assert_eq!(
                    world.spawn_vehicle(at(p, r, second - short, 0)),
                    Err(SpawnError::UnsafeFollower { follower: leader })
                );
                assert_eq!(before, world.capture_snapshot().unwrap());
            }
            let extra = world.spawn_vehicle(at(p, r, second + 1, 0)).unwrap();
            world.despawn_vehicle(extra).unwrap();
            world.spawn_vehicle(at(p, r, second, 0)).unwrap();
            assert_eq!(rank(world, &t, i), after_remove);
        }
        matrix::equal_state(&w, &cold);
        let mut last = after_remove;
        let mut paid = None;
        for tick in 2..=600 {
            w.step(TickInput::new(STEP)).unwrap();
            cold.step(TickInput::new(STEP)).unwrap();
            matrix::equal(&w, &cold);
            let now = rank(&w, &t, i);
            assert!(now < last, "path={i} tick={tick} {last}->{now}");
            last = now;
            if w.state.conflict_read().duties().is_empty() && paid.is_none() {
                paid = Some(tick);
                assert!(front(&t, i, w.vehicle(a.vehicle).unwrap()) >= first);
                cold = resume(&t, &w);
            }
            if now == 0 {
                assert!(tick * STEP <= deadline);
                assert!(front(&t, i, w.vehicle(h).unwrap()) >= target);
                assert!(paid.is_some());
                eprintln!(
                    "stack path={i} initial={initial} paid={paid:?} release={tick} deadline_ms={deadline}"
                );
                break;
            }
            for world in [&mut w, &mut cold] {
                replace_last(world, p, second);
                assert_eq!(rank(world, &t, i), now);
            }
        }
        assert_eq!(last, 0);
        assert_eq!(w.vehicle(h).unwrap().route(), route);
        drain(&t, &mut w, &mut cold, i, false);
    }
}

#[test]
fn losing_a_required_leader_is_not_a_valid_cold_restore() {
    let t = compile(&junction_with_room(ROOM));
    let mut w = start(&t, 0, 0, 1_000);
    w.step(TickInput::new(STEP)).unwrap();
    let good = w.capture_snapshot().unwrap();
    for remove in [0, 1] {
        let mut broken = good.clone();
        let duty = &mut broken
            .vehicles
            .iter_mut()
            .find_map(|v| v.conflict_reservation.as_mut())
            .unwrap()
            .clearing_duties;
        assert_eq!(duty.len(), 2);
        duty.remove(remove);
        let x = checked(&t, profiles(), 3);
        let r = crate::restore_lfrs(
            &crate::encode_lfrs(&broken),
            x.revision,
            x.profiles,
            x.source,
            x.config,
            x.execution,
            crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
        );
        assert!(matches!(
            r,
            Err(crate::SnapshotRestoreError::Install(
                InstallError::Clearance(ClearanceError::Deadline(_))
            ))
        ));
    }
    let mut cold = resume(&t, &w);
    drain(&t, &mut w, &mut cold, 0, true);
}

#[test]
fn changing_the_signal_twice_protects_the_original_queue_until_release() {
    let trials = [100, 300, 200].map(|green| {
        let mut j = junction_with_room(ROOM);
        j.signal.as_mut().unwrap().phases_ms[0] = green;
        compile(&j)
    });
    for (a, b) in [(0, 1), (1, 0)] {
        let mut w = start(&trials[a], 0, 0, 1_000);
        w.step(TickInput::new(STEP)).unwrap();
        let h = owner(&w);
        let earliest = u64::from(trials[0].signal().unwrap().phases_ms[2]) + 200;
        let initial = w.state.clearance_windows(h).unwrap().original;
        assert_eq!(w.state.conflict_read().duties().len(), 2);
        let mut before_rank = rank(&w, &trials[a], 0);
        for (from, to) in [(a, b), (b, 2)] {
            let next = &trials[to];
            let diff = next.diff_from(&trials[from]).unwrap();
            let mut tx =
                revisions::prepare_input(&mut w, checked(next, profiles(), 1), &diff).unwrap();
            w.step(TickInput::new(STEP)).unwrap();
            tx.pump(&mut w).unwrap();
            let _events = tx.commit(&mut w).unwrap();
            let win = w.state.clearance_windows(h).unwrap();
            assert_eq!(win.original, initial);
            assert_eq!(win.tightest.unwrap_or(win.original).deadline_ms, earliest);
            let now = rank(&w, next, 0);
            assert!(now > 0 && now < before_rank);
            before_rank = now;
            let cold = resume(next, &w);
            assert_eq!(now, rank(&cold, next, 0));
        }
        let t = &trials[2];
        let mut other = resume(t, &w);
        drain(t, &mut w, &mut other, 0, true);
    }
}

#[test]
fn braking_preview_stops_at_the_gate_until_the_dependency_is_gone() {
    let t = compile(&junction_with_room(ROOM));
    for i in [0, 1] {
        let p = &t.paths()[i];
        let mut w = TrafficWorld::install(checked(&t, profiles(), 1)).unwrap();
        let route = register(&mut w, &t)[i];
        let h = spawn(&mut w, route, 0, 26_000, 5_000);
        let station = p.clear_mm + 2 * LENGTH + GAP + 1;
        let wall = station + GAP + LENGTH;
        w.spawn_vehicle(at(p, route, station, 0)).unwrap();
        w.spawn_vehicle(at(p, route, wall, 0)).unwrap();
        let mut cold = resume(&t, &w);
        let mut stopped = false;
        for _ in 0..160 {
            let before = w.vehicle(h).unwrap();
            w.step(TickInput::new(STEP)).unwrap();
            cold.step(TickInput::new(STEP)).unwrap();
            matrix::equal(&w, &cold);
            let after = w.vehicle(h).unwrap();
            assert!(after.speed_mm_s() >= before.speed_mm_s().saturating_sub(450));
            assert!(front(&t, i, after) <= 0);
            assert!(w.conflict_reservation(h).is_none());
            if after.speed_mm_s() == 0 {
                stopped = true;
                break;
            }
            for world in [&mut w, &mut cold] {
                replace_last(world, p, wall);
            }
        }
        assert!(stopped);
        drain(&t, &mut w, &mut cold, i, true);
    }
}

#[test]
fn replacing_a_completed_vehicle_cannot_bypass_a_duty() {
    let t = compile(&junction_with_room(ROOM));
    let mut w = TrafficWorld::install(checked(&t, profiles(), 1)).unwrap();
    let routes = register(&mut w, &t);
    let r = routes[0];
    let p = &t.paths()[0];
    let second = p.clear_mm + LENGTH + 2 * STRIDE;
    let end = *t.paths()[1].stations_mm.last().unwrap();
    let done = w
        .spawn_vehicle(at(&t.paths()[1], routes[1], end - 1_000, 1_000))
        .unwrap();
    for _ in 0..100 {
        w.step(TickInput::new(STEP)).unwrap();
        if w.vehicle(done).unwrap().status() == VehicleStatus::Completed {
            break;
        }
    }
    assert_eq!(w.vehicle(done).unwrap().status(), VehicleStatus::Completed);
    spawn(&mut w, r, 0, 36_000, 1_000);
    let first = w.spawn_vehicle(at(p, r, second - STRIDE - 5, 0)).unwrap();
    let last = w.spawn_vehicle(at(p, r, second - 10, 0)).unwrap();
    w.step(TickInput::new(STEP)).unwrap();
    w.despawn_vehicle(last).unwrap();
    let before = w.capture_snapshot().unwrap();
    let attempt = at(p, r, second - 1, 0);
    assert_eq!(
        w.replace_completed_vehicle(done, attempt),
        Err(crate::ReplaceError::UnsafeFollower { follower: first })
    );
    assert_eq!(before, w.capture_snapshot().unwrap());
    let mut alt = resume(&t, &w);
    let record = w
        .replace_completed_vehicle(done, at(p, r, second, 0))
        .unwrap();
    assert_ne!(record.new, record.old);
    // 在另一份相同初态中，先等义务兑现，再在前车车尾更近 1 mm 处替换。
    let done = alt.state.committed.live_order[0];
    let h = alt.state.committed.live_order[1];
    let r = alt.vehicle(h).unwrap().route();
    assert!(!alt.state.conflict_read().duties().is_empty());
    let mut ahead = alt.spawn_vehicle(at(p, r, second, 0)).unwrap();
    for _ in 0..50 {
        alt.step(TickInput::new(STEP)).unwrap();
        alt.despawn_vehicle(ahead).unwrap();
        if alt.state.conflict_read().duties().is_empty() {
            break;
        }
        ahead = alt.spawn_vehicle(at(p, r, second, 0)).unwrap();
    }
    assert!(alt.state.conflict_read().duties().is_empty());
    assert!(alt.conflict_reservation(h).is_some());
    alt.replace_completed_vehicle(done, at(p, r, second - 1, 0))
        .unwrap();
    for world in [&mut w, &mut alt] {
        let mut cold = resume(&t, world);
        for _ in 0..800 {
            world.step(TickInput::new(STEP)).unwrap();
            cold.step(TickInput::new(STEP)).unwrap();
            matrix::equal(world, &cold);
            if drained(world) {
                break;
            }
        }
        assert!(drained(world));
    }
}

#[test]
fn a_mixed_slow_queue_keeps_the_bound_through_every_stop() {
    let t = compile(&junction_with_room(ROOM));
    let mut slow = test_profiles::car("slow", "motor");
    slow.iidm.desired_speed_meters_per_second = 0.15;
    let set = test_profiles::compile(MODULE, &[test_profiles::car("fast", "motor"), slow]);
    let slow = set
        .profiles()
        .iter()
        .position(|v| v.desired_speed_mm_s() == 150)
        .unwrap() as u32;
    let i = 0;
    let mut w = TrafficWorld::install(checked(&t, set.clone(), 1)).unwrap();
    let r = register(&mut w, &t)[i];
    let p = &t.paths()[i];
    // 慢车需要从门前加速进入，第二辆前车不断重新生成。
    let h = spawn(&mut w, r, slow, 36_000, 150);
    let target = p.clear_mm + LENGTH;
    for (pos, profile) in [(target + 6_500, 1 - slow), (target + 13_000, 0)] {
        let at = p.stations_mm.partition_point(|&s| s <= pos) - 1;
        w.spawn_vehicle(
            VehicleSpawnInput::new(
                VehicleProfileOrdinal::from_raw(profile),
                r,
                at as u32,
                (pos - p.stations_mm[at]) as u32,
                0,
            )
            .with_open_entrance(),
        )
        .unwrap();
    }
    w.step(TickInput::new(STEP)).unwrap();
    assert_eq!(w.state.conflict_read().duties().len(), 2);
    let mut cold =
        matrix::resume_input(&w.capture_snapshot().unwrap(), checked(&t, set.clone(), 3));
    let mut last = rank(&w, &t, i);
    let second = target + 2 * STRIDE;
    for tick in 2..=6_000 {
        if tick < 50 {
            for world in [&mut w, &mut cold] {
                let before = rank(world, &t, i);
                replace_last(world, p, second);
                assert!(rank(world, &t, i) <= before);
            }
            last = rank(&w, &t, i);
        }
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        let snap = matrix::equal(&w, &cold);
        if tick == 1000 {
            cold = matrix::resume_input(&snap, checked(&t, set.clone(), 3));
        }
        let now = rank(&w, &t, i);
        if last > 0 {
            assert!(now < last);
            if now == 0 {
                assert!(front(&t, i, w.vehicle(h).unwrap()) >= target);
                eprintln!("mixed long released={tick}");
            }
        }
        last = now;
        if drained(&w) {
            assert_eq!(last, 0);
            eprintln!("mixed long drained={tick}");
            return;
        }
    }
    panic!("slow mixed queue never drained")
}

#[test]
fn time_alone_cannot_cover_a_merge_or_an_upstream_parking_pool() {
    let control = junction_with_room(ROOM);
    let baseline = compile(&control);
    TrafficWorld::install(checked(&baseline, profiles(), 1)).unwrap();
    let mut parked = control.clone();
    let pool = parking::with_pool();
    parked.accesses = pool.accesses;
    parked.parking = pool.parking;
    let parking_trial = compile(&parked);
    assert_eq!(parking_trial.paths(), baseline.paths());
    assert_eq!(parking_trial.zones(), baseline.zones());
    assert_eq!(parking_trial.signal(), baseline.signal());
    for (label, mut j) in [
        ("parking", parked),
        ("merge", shared_exit::merge()),
        ("both", shared_exit::alternatives()),
    ] {
        if j.signal.is_none() {
            j.roads[1].outside_mm = (LENGTH + ROOM) as u32;
            let plain = compile(&j);
            j.signal = Some(conservative_signal(&plain));
        }
        // 给每条流远多于两辆前车所需的损失拍。两组共用出口与基准的出口余量相同。
        let signal = j.signal.as_mut().unwrap();
        signal.phases_ms[0] = 120_000;
        for c in &mut signal.clearance {
            c.lost_steps = 1_500_000;
            c.clear_ms = 100 * (c.distance_mm + c.lost_steps);
            signal.phases_ms[2] = signal.phases_ms[2].max(c.clear_ms);
        }
        let trial = compile(&j);
        for path in trial.paths() {
            assert_eq!(
                *path.stations_mm.last().unwrap() - path.clear_mm - LENGTH,
                ROOM
            );
        }
        TrafficWorld::install(input(&trial, profiles(), 1)).unwrap();
        let result = TrafficWorld::install(checked(&trial, profiles(), 1));
        assert!(
            matches!(
                result,
                Err(InstallError::Clearance(ClearanceError::Missing { .. }))
            ),
            "{label}"
        );
        eprintln!("terminal excluded={label} room={ROOM} lost_steps=1500000");
    }
}

#[test]
fn a_distant_crossing_permit_is_not_covered_by_the_terminal_proof() {
    let mut j = junction_with_room(ROOM);
    for x in [50_000, 46_500] {
        let entry = j.roads.len();
        j.roads.push(road(4, [x, -30_000], Heading::North));
        j.roads.push(road(4, [x, 30_000], Heading::North));
        j.paths.push(Movement {
            entry,
            exit: entry + 1,
            ..j.paths[1]
        });
        let signal = j.signal.as_mut().unwrap();
        signal.path_groups.push(0);
        signal.clearance.push(signal.clearance[1]);
    }
    j.accesses.push(turn::Access {
        sides: vec![(4, 14_000, 15_000), (6, 14_000, 15_000)],
        trace: Rectangle {
            min: [46_400, -45_000],
            max: [50_100, -44_000],
        },
        parking: false,
    });
    let baseline = compile(&j);
    assert_eq!(baseline.zones().len(), 1);
    TrafficWorld::install(checked(&baseline, profiles(), 1)).unwrap();
    j.crossing = Some(0);
    let trial = compile(&j);
    assert_eq!(trial.paths(), baseline.paths());
    assert_eq!(trial.zones(), baseline.zones());
    assert_eq!(trial.signal(), baseline.signal());
    TrafficWorld::install(input(&trial, profiles(), 1)).unwrap();
    assert!(matches!(
        TrafficWorld::install(checked(&trial, profiles(), 1)),
        Err(InstallError::Clearance(ClearanceError::Missing { .. }))
    ));
}
