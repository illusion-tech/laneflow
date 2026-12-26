//! 略过旁支前车获准之后，其他操作不得使任何一方到不了所需的位置（联合设计 §6.6、§6.11）。

use super::super::cross_edge_gap::lifecycle::revise;
use super::passing::{
    FROM_STOP, LEADER, LEFT, Passing, RIGHT, THRU, THRU_CLEAR_MM, clearance_mm, merge_beyond,
    rest_limit_mm, returning,
};
use super::*;
use crate::CutoverError;

impl Bench {
    /// 直行车略过还没有让开的左转车而获准，返回直行车的下标。
    fn granted_past(&mut self, route: Route) -> usize {
        let subject = self.meets(route);
        let granted = self.until(5_000, |scene| scene.granted(subject));
        assert!(granted.is_some() && self.holds(LEADER) && self.holds(subject));
        assert!(self.branch_gap(subject, LEADER).is_some());
        subject
    }
}

#[test]
fn a_vehicle_may_not_be_placed_where_it_strands_a_passage() {
    // 左转车将停在恰好让开的位置，所以驶得较慢。
    let clearance = clearance_mm(10.0);
    let limit_mm = rest_limit_mm(100);
    let leader_mm = FORK_MM + clearance + CAR_MM;
    let subject_mm = FORK_MM + THRU_CLEAR_MM + CAR_MM;
    let short = |parking| Passing {
        left_m: 10.0,
        parking,
        ..Passing::new(clearance)
    };
    let scene = bench(short(Vec::new()).network(), 100, 1, &[]);
    let right_mm = FORK_MM + scene.relation("in", "thru", "right")[0];
    // 新车的路线、车尾里程，以及因它而不能清空的车辆。
    for (name, route, rear_mm, stranded) in [
        ("左转车前方", LEFT, leader_mm + limit_mm, Some(LEADER)),
        ("左转车前方多 1 mm", LEFT, leader_mm + limit_mm + 1, None),
        ("直行车前方", THRU, subject_mm + limit_mm, Some(1)),
        ("直行车前方多 1 mm", THRU, subject_mm + limit_mm + 1, None),
        ("第三条分支，还没有让开", RIGHT, right_mm - 1, Some(1)),
        ("第三条分支，已经让开", RIGHT, right_mm, None),
    ] {
        let front_mm = rear_mm + CAR_MM;
        for leaving in [false, true] {
            let network = || {
                let exit_mm = |start_m: u32| f64::from(front_mm - FORK_MM - start_m) / 1_000.0;
                let start_m = if route == THRU { 20_000 } else { 10_000 };
                let stop_m = f64::from(clearance + CAR_MM - 10_000) / 1_000.0;
                short(vec![("left-out", stop_m), (route[2], exit_mm(start_m))])
            };
            let mut scene = bench(network().network(), 100, 1, &[FROM_STOP]);
            scene.stop_at_on(LEADER, 2, clearance + CAR_MM - 10_000);
            let subject = scene.granted_past(THRU);
            let vehicle = stranded.map(|car: usize| scene.cars[car].vehicle);
            if leaving {
                let expected =
                    vehicle.map(|follower| ParkingError::LeaveUnsafeFollower { follower });
                assert_eq!(
                    scene.leaves_parking(route, front_mm).err(),
                    expected,
                    "{name}"
                );
            } else {
                let expected = vehicle.map(|follower| SpawnError::UnsafeFollower { follower });
                let result = scene.spawn((route, 0, front_mm, 0));
                assert_eq!(result.err(), expected, "{name}");
            }
            let done = scene.until(60_000, |scene| scene.completed(subject));
            assert!(done.is_some(), "{name}");
            assert_eq!(scene.front_mm(LEADER), leader_mm, "{name}");

            // 没有车辆持有预约时，同一处可以放入。
            let mut scene = bench(network().network(), 100, 1, &[]);
            if leaving {
                scene.leaves_parking(route, front_mm).unwrap();
            } else {
                scene.spawn((route, 0, front_mm, 0)).unwrap();
            }
        }
    }
}

#[test]
fn a_placement_examines_only_the_reservations_it_could_affect() {
    let clearance = clearance_mm(10.0);
    let stop_mm = clearance + CAR_MM - 10_000;
    let network = Passing {
        left_m: 10.0,
        parking: vec![("left-out", f64::from(stop_mm) / 1_000.0)],
        ..Passing::new(clearance)
    };
    let mut scene = bench(network.network(), 100, 1, &[FROM_STOP]);
    scene.stop_at_on(LEADER, 2, stop_mm);
    let subject = scene.granted_past(THRU);
    let owners = |scene: &mut Bench, route, front_mm| {
        let (input, _) = scene.input_on(route, 0, front_mm, 0);
        let state = &mut scene.world.state;
        let profile = state
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(input.profile())
            .unwrap();
        state.ensure_current_occupancy().unwrap();
        let new = crate::kernel::placement::preview_vehicle(input, profile, CAR_MM);
        let near = state.passage_holders_near(&new).unwrap();
        let all = state.conflict_read().committed_reservations();
        assert_eq!(all.len(), 2);
        near.into_iter()
            .map(|at| all[at].owner())
            .collect::<Vec<_>>()
    };
    let [leader, subject] = [LEADER, subject].map(|car| scene.cars[car].vehicle);
    // 停在直行车所需的位置之后，两份声明都不远；再往前 40 m 就都不相关。
    let near_mm = FORK_MM + THRU_CLEAR_MM + 2 * CAR_MM + MIN_GAP_MM;
    assert!(owners(&mut scene, THRU, near_mm).contains(&subject));
    assert_eq!(owners(&mut scene, THRU, near_mm + 40_000), []);
    // 左转车已经驶过分流点，由旁支记录找到。
    assert!(owners(&mut scene, RIGHT, FORK_MM + 1).contains(&leader));
}

#[test]
fn a_revision_may_not_add_a_merge_that_strands_a_passage() {
    let limit_mm = rest_limit_mm(100);
    for (name, side, beyond_mm, refused) in [
        ("汇入点妨碍左转车让开", "left-out", limit_mm, true),
        ("汇入点再远 1 mm", "left-out", limit_mm + 1, false),
        ("汇入第三条分支", "right-out", limit_mm, false),
    ] {
        let (left_m, clearance) = merge_beyond(beyond_mm);
        let network = |side| {
            Passing {
                left_m,
                side,
                ..Passing::new(clearance)
            }
            .network()
        };
        let (mut scene, revision) = revise(network(None), network(Some(side)), &[FROM_STOP]);
        scene.granted_past(THRU);
        let before = scene.world.capture_snapshot().unwrap();
        let result = scene
            .prepare(&revision)
            .and_then(|transaction| transaction.commit(&mut scene.world).map(|_| ()));
        let expected = if refused {
            Err(CutoverError::ConflictRevalidationFailed)
        } else {
            Ok(())
        };
        assert_eq!(result, expected, "{name}");
        if refused {
            assert_eq!(scene.world.capture_snapshot().unwrap(), before);
            // 左转车让开之后切换成功。
            let cleared = |scene: &mut Bench| scene.branch_gap(1, LEADER).is_none();
            assert!(scene.until(10_000, cleared).is_some());
            let transaction = scene.prepare(&revision).unwrap();
            let _ = transaction.commit(&mut scene.world).unwrap();
        }
        assert!(scene.finishes(), "{name}");
    }
}

#[test]
fn a_revision_reads_the_vehicles_ahead_as_they_are_now() {
    // 新修订在左转车让开的位置之后增加汇入点，它因此让不开，妨碍直行车。原修订中它能否让开，取决于前方车辆的车尾。
    // 这辆车走一拍后恰好留够空间时，妨碍是切换后才有的，须拒绝；还差 1 mm 时，切换以前已经妨碍，不拒绝。占用索引
    // 在步进以后还停在拍初，结论不能受它影响。
    let limit_mm = rest_limit_mm(100);
    let (left_m, clearance) = merge_beyond(limit_mm);
    let leader_mm = FORK_MM + clearance + CAR_MM;
    let network = |side| {
        Passing {
            left_m,
            side,
            ..Passing::new(clearance)
        }
        .network()
    };
    // 前方车辆在这一拍的行程。
    let step_mm = 507;
    for (room_mm, refused) in [(limit_mm, false), (limit_mm + 1, true)] {
        let expected = refused.then_some(CutoverError::ConflictRevalidationFailed);
        for (early, rebuilt) in [(false, false), (false, true), (true, false), (true, true)] {
            let name = format!("{room_mm}，先准备 {early}，重建索引 {rebuilt}");
            let (mut scene, revision) =
                revise(network(None), network(Some("left-out")), &[FROM_STOP]);
            let subject = scene.granted_past(THRU);
            let rear_mm = leader_mm + room_mm;
            scene.place((LEFT, 0, rear_mm + CAR_MM - step_mm, 5_000));
            let ready = early.then(|| scene.prepare(&revision).unwrap());
            scene.step_gently();
            assert_eq!(scene.front_mm(2) - CAR_MM, rear_mm, "{name}");
            assert!(scene.holds(LEADER) && scene.holds(subject), "{name}");
            assert!(scene.branch_gap(subject, LEADER).is_some(), "{name}");
            assert!(!scene.world.state.occupancy_current(), "{name}");
            if rebuilt {
                scene.world.state.ensure_current_occupancy().unwrap();
            }
            let before = scene.world.capture_snapshot().unwrap();
            let result =
                ready
                    .map_or_else(|| scene.prepare(&revision), Ok)
                    .and_then(|mut transaction| {
                        while !transaction.pump(&mut scene.world)?.caught_up {}
                        transaction.commit(&mut scene.world).map(|_| ())
                    });
            assert_eq!(result.err(), expected, "{name}");
            if refused {
                assert_eq!(scene.world.capture_snapshot().unwrap(), before, "{name}");
            }
            assert!(scene.finishes(), "{name}");
        }
    }
}

#[test]
fn a_leader_that_returns_after_clearing_does_not_strand_the_subject() {
    // 汇入点已在授权时计入，左转车改绑到驶回的路线后，直行车仍能清空。
    let route: Route = &["in", "thru", "joined"];
    let clear_mm =
        bench(returning(6_000, 12.0, false).0, 100, 1, &[]).relation("in", "thru", "left")[0];
    let (_, join_mm) = returning(clear_mm, 12.0, false);
    let required_mm = join_mm - rest_limit_mm(100) - 1;
    let thru_clear_m = f64::from(required_mm - CAR_MM) / 1_000.0;
    let (mut network, _) = returning(clear_mm, thru_clear_m, false);
    network.parking = vec![("off", 40.0), ("joined", 0.5)];
    let off: Route = &["in", "left", "loop", "off"];
    let mut scene = bench(network, 100, 1, &[(off, 0, STOP_MM, 500)]);
    scene.stop_at_on(LEADER, 3, 40_000);
    let subject = scene.granted_past(route);
    let released = |scene: &mut Bench| !scene.holds(LEADER);
    assert!(scene.until(10_000, released).is_some());
    let back: Route = &["in", "left", "loop", "joined"];
    scene.rebind(LEADER, back, "joined").unwrap();
    assert!(scene.holds(subject));
    // 左转车停在汇入点之后 0.5 m，直行车停在它后面，但已经清空。
    let cleared = |scene: &mut Bench| !scene.holds(subject);
    assert!(scene.until(60_000, cleared).is_some());
    assert!(scene.front_mm(subject) >= FORK_MM + required_mm);
    assert!(scene.front_mm(LEADER) > FORK_MM + required_mm);
}

/// 直行的冲突段在路口内 0.5 m 处结束，出口在 `fork_m` 处分叉。
fn forking(fork_m: f64) -> Network {
    let mut network = Passing {
        left_m: 20.0,
        radius_m: 80.0,
        ..Passing::new(6_000)
    }
    .network();
    network.roads.retain(|(key, ..)| *key != "thru-out");
    network.turns.retain(|(key, ..)| *key != "thru");
    network.turns.push(("thru", 0.0, 4.0));
    network.roads.extend([
        ("thru-out", 4.0, fork_m),
        ("out-a", fork_m, fork_m + 60.0),
        ("out-b", fork_m, fork_m + 60.0),
    ]);
    let (links, paths) = joined(vec![
        path("out-a-path", &["thru-out", "out-a"], &[]),
        path("out-b-path", &["thru-out", "out-b"], &[]),
    ]);
    network.links.extend(links);
    network.paths.extend(paths);
    for stream in &mut network.streams {
        if stream.key == "thru-a" {
            (stream.entry, stream.exit) = ((1, 0.1), (1, 0.5));
        }
    }
    network.curves.push(("out-b", Curve::turn(fork_m, TURN_M)));
    network.parking = vec![("out-a", 40.0), ("out-b", 40.0)];
    network
}

#[test]
fn a_holder_keeps_its_relations_even_when_the_fork_is_beyond_its_path() {
    // 直行车须到达 5 m，连同其后的一段共保留约 7 m。左转较缓，直行车在 10 m 处走哪条分支仍影响两车的
    // 关系；30 m 处的分叉没有影响。
    let on: Route = &["in", "thru", "thru-out", "out-a"];
    let off: Route = &["in", "thru", "thru-out", "out-b"];
    for (fork_m, allowed) in [(10.0, false), (30.0, true)] {
        let mut scene = bench(forking(fork_m), 100, 1, &[(on, 0, STOP_MM, 0)]);
        scene.reserve(0, on, "out-a");
        assert!(scene.until(5_000, |scene| scene.holds(0)).is_some());
        let result = scene.rebind(0, off, "out-b");
        let expected = if allowed {
            Ok(())
        } else {
            Err(ParkingError::ConflictTraversalActive)
        };
        assert_eq!(result, expected, "{fork_m}");
        assert!(scene.holds(0));
        assert!(scene.until(60_000, |scene| !scene.holds(0)).is_some());
    }
}

#[test]
fn followers_join_a_head_that_passed_a_leader_but_not_across_one() {
    let clearance = clearance_mm(12.0);
    // 链尾与候选之间隔着还没有让开的左转车时不能跟入；没有左转车时可以。
    for between in [false, true] {
        // 链首被前面的车辆挡在清空所需的位置之前几毫米，一直持有预约。
        let ahead_mm = FORK_MM + THRU_CLEAR_MM + 2 * CAR_MM + MIN_GAP_MM;
        let cars = [(THRU, 0, STOP_MM, 0), (THRU, 0, ahead_mm, 0)];
        let network = Passing {
            parking: vec![("thru-out", f64::from(ahead_mm - STOP_MM - 20_000) / 1_000.0)],
            ..Passing::new(clearance)
        };
        let mut scene = bench(network.network(), 100, 1, &cars);
        scene.stop_at(1, ahead_mm - STOP_MM - 20_000);
        let rests = |scene: &mut Bench| scene.front_mm(0) > STOP_MM && scene.speed_mm_s(0) == 0;
        assert!(scene.until(20_000, rests).is_some());
        assert!(scene.holds(0));
        if between {
            scene.place((LEFT, 0, STOP_MM, 0));
            let near = |scene: &mut Bench| scene.front_mm(2) >= FORK_MM + 7_500;
            assert!(scene.until(20_000, near).is_some());
        }
        let ahead = scene.cars.remove(1);
        scene.world.despawn_vehicle(ahead.vehicle).unwrap();
        scene.place((THRU, 0, STOP_MM, 0));
        let candidate = scene.cars.len() - 1;
        scene.step_gently();
        assert_eq!(scene.granted(candidate), !between);
        assert!(scene.finishes());
    }

    // 链首略过左转车之后，后车可以跟入。转弯较缓时，左转车让开之前两辆直行车都能到停止线。
    let gentle = |clear_mm, parking| Passing {
        left_m: 24.0,
        radius_m: 120.0,
        parking,
        ..Passing::new(clear_mm)
    };
    let clearance =
        bench(gentle(6_000, Vec::new()).network(), 100, 1, &[]).relation("in", "thru", "left")[0];
    let station_mm = clearance + CAR_MM + 100 - 24_000;
    let parking = vec![("left-out", f64::from(station_mm) / 1_000.0)];
    let cars = [
        (LEFT, 0, STOP_MM, 0),
        (THRU, 0, STOP_MM - 6_500, 0),
        (THRU, 0, STOP_MM - 13_000, 0),
    ];
    let mut scene = bench(gentle(clearance, parking).network(), 100, 1, &cars);
    scene.stop_at_on(LEADER, 2, station_mm);
    let mut joined = false;
    let done = scene.until(60_000, |scene| {
        joined |= scene.granted(2) && scene.holds(1) && scene.branch_gap(1, LEADER).is_some();
        scene.completed(1) && scene.completed(2)
    });
    assert!(joined && done.is_some());
}

#[test]
fn left_turners_and_through_vehicles_sharing_a_lane_all_clear() {
    // 等候的左转车，车尾分别在共用边上、让开位置之前和让开位置之后。
    for layout in [Layout::AtStop, Layout::Inside, Layout::Deep] {
        for delta_ms in [4, 100, 1_000] {
            let wait_mm = layout.wait_mm();
            let behind_mm = STOP_MM.min(behind(wait_mm));
            let cars = [
                ("s-left", wait_mm, 0),
                ("s-thru", behind_mm - 100, 0),
                ("n-left", wait_mm, 0),
                ("n-thru", behind_mm - 100, 0),
            ];
            let mut scene = Scene::new(layout, delta_ms, &cars);
            let clears = (0..120_000 / delta_ms).any(|_| {
                scene.step();
                scene.all_completed()
            });
            assert!(clears, "{layout:?} {delta_ms} ms");
        }
    }
}

#[test]
fn a_waiting_leader_decides_even_beside_one_that_drives_on() {
    // 左转车在路口内等候让行，右转车正在驶离，两车的投影位置相同。以静止的一辆为前车，直行车被它挡住。
    let cars = [
        ("n-left", Layout::Inside.wait_mm(), 0),
        ("n-thru", 53_000, 0),
        ("s-thru", 40_000, 5_000),
    ];
    for beside in [false, true] {
        let mut scene = Scene::new(Layout::Inside, 100, &cars);
        scene.step();
        assert_eq!(scene.speed_mm_s(0), 0);
        if beside {
            let (input, stations) = scene.input(("n-right", Layout::Inside.wait_mm(), 2_000));
            let state = &mut scene.world.state;
            let vehicle = state.place_existing_active_vehicle(input).unwrap();
            scene.cars.push(Placed { vehicle, stations });
        }
        assert!(scene.held(1), "{beside}");
        scene.world.state.rebuild_occupancy_index().unwrap();
        assert!(scene.held(1), "{beside}");
    }
}

#[test]
fn random_arrivals_and_placements_never_strand_a_vehicle() {
    let clearance = clearance_mm(12.0);
    let network = compile_module(module(Passing::new(clearance).network()));
    let mut placed = 0;
    for seed in 0..40 {
        let mut draw = Draw(seed);
        let [mut serial, mut pooled] = [1, 4].map(|workers| {
            let mut scene = Scene::install(Arc::clone(&network), (), 100, workers);
            let mut draw = Draw(1_000 + seed);
            for at in 0..6 {
                let route = [LEFT, THRU, RIGHT][draw.next(3) as usize];
                scene.place((route, 0, STOP_MM - at * 7_000 - draw.next(400), 0));
            }
            scene
        });
        let mut restored: Option<Bench> = None;
        let mut ticks = 0;
        while !serial.all_completed() {
            ticks += 1;
            assert!(ticks < 1_500, "{seed}");
            serial.step();
            pooled.step();
            if let Some(other) = restored.as_mut() {
                other.step();
                assert_eq!(serial.digest(), other.digest(), "{seed}: {ticks}");
            }
            assert_eq!(serial.digest(), pooled.digest(), "{seed}: {ticks}");
            serial.agrees_with_scan("随机到达");
            if ticks == 60 {
                let snapshot = serial.world.capture_snapshot().unwrap();
                restored = Some(reload(&serial, &snapshot).unwrap());
            }
            // 前 6 s 内随机放入静止的车辆，接纳与否由准入决定。
            if ticks < 60 && draw.next(3) == 0 {
                let route = [LEFT, THRU, RIGHT][draw.next(3) as usize];
                let run = (route, 0, FORK_MM + 1 + draw.next(24_000), 0);
                let result = serial.spawn(run);
                assert_eq!(result, pooled.spawn(run));
                placed += usize::from(result.is_ok());
            }
        }
    }
    assert!(placed > 40, "{placed}");
}
