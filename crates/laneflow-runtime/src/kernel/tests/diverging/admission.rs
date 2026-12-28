//! 放入车辆、停车路线重绑、修订切换和快照恢复时，对旁支关系的检查。

use super::super::cross_edge_gap::lifecycle::{Revision, revise};
use super::*;
use crate::kernel::diverging::{Standing, stands};
use crate::{CutoverError, ParkingError, ReplaceError, SpawnError};

impl Bench {
    /// 不经索引，逐辆核对 `car` 与其他车辆的旁支关系：间隙不为负，并且后车来得及停住。
    fn accepted_by_scan(&self, car: usize) -> bool {
        let read = self.world.state.read_view();
        let traffic = read.binding.revision.traffic();
        let accepts = |follower: usize, leader: usize| {
            let [behind, ahead] = [follower, leader].map(|car| self.state(car));
            let bodies = [&behind, &ahead].map(|state| read.body_of(state).unwrap());
            match stands(traffic, bodies[0], bodies[1]) {
                Some(Standing::Leads(link)) => read.stops_behind(&behind, link.gap_mm).unwrap(),
                Some(Standing::Level) => false,
                None => true,
            }
        };
        (0..self.cars.len())
            .filter(|other| *other != car)
            .all(|other| accepts(car, other) && accepts(other, car))
    }

    /// 旁支索引与按已提交状态重建的结果相同。
    fn index_is_current(&mut self) {
        let state = &mut self.world.state;
        state.ensure_current_occupancy().unwrap();
        let kept = state.derived.occupancy.branches.fingerprint();
        state.rebuild_occupancy_index().unwrap();
        assert_eq!(kept, state.derived.occupancy.branches.fingerprint());
    }
}

#[test]
fn a_route_must_say_where_the_vehicle_came_from_until_its_rear_has_cleared() {
    let network = compile_module(module(rejoining(12.0).0));
    let (mut missing, mut cleared) = (0, 0);
    for route in [DIRECT, DETOUR, AWAY, AWAY_LEFT] {
        let mut scene = Scene::install(Arc::clone(&network), (), 100, 1);
        // 依次去掉路线开头的几条边。
        let routes: Vec<_> = (0..route.len())
            .map(|from| scene.input_on(&route[from..], 0, 1, 0).0.route())
            .collect();
        let read = scene.world.state.read_view();
        let routes: Vec<_> = routes
            .iter()
            .map(|route| read.compiled_route(*route).unwrap())
            .collect();
        for front_mm in (i64::from(FORK_MM)..i64::from(FORK_MM) + 24_000).step_by(97) {
            let hop = routes[0].cursor_before(front_mm);
            let progress_mm = front_mm - routes[0].mileage_mm(hop as u32, 0).unwrap();
            let on = |from: usize| {
                Body::new(
                    routes[from],
                    (hop - from) as u32,
                    progress_mm as u32,
                    CAR_MM,
                )
                .unwrap()
            };
            for from in 0..=hop {
                let expected = on(0)
                    .open_points()
                    .all(|(_, point)| point.hop as usize >= from);
                assert_eq!(read.branch_origin_known(on(from)), expected, "{front_mm}");
                *if expected { &mut cleared } else { &mut missing } += usize::from(from > 0);
            }
        }
    }
    assert!(missing > 100 && cleared > 100);

    // 对两条分支中较远的一处让开之后，才可以略去共用边。
    let network = compile_module(module(fan(vec![CAR])));
    let scene = Scene::install(Arc::clone(&network), (), 100, 1);
    let release_mm = ["mid", "right"]
        .map(|follower| scene.relation("in", follower, "left")[0])
        .into_iter()
        .max()
        .unwrap();
    for (rear_mm, expected) in [
        (0, Some(SpawnError::BranchOriginMissing)),
        (release_mm - 1, Some(SpawnError::BranchOriginMissing)),
        (release_mm, None),
    ] {
        let mut scene = Scene::install(Arc::clone(&network), (), 100, 1);
        let run = (&LEFT[1..], 0, rear_mm + CAR_MM, 0);
        assert_eq!(scene.spawn(run).err(), expected, "{rear_mm}");
        let mut scene = Scene::install(Arc::clone(&network), (), 100, 1);
        scene
            .spawn((LEFT, 0, FORK_MM + rear_mm + CAR_MM, 0))
            .unwrap();
    }
}

#[test]
fn placement_agrees_with_a_full_scan_in_either_order() {
    let network = compile_module(module(fan(vec![CAR])));
    let mut draw = Draw(1_790);
    let [mut accepted, mut refused] = [0; 2];
    for _ in 0..1_500 {
        // 每条分支至多一辆；最多一辆还在共用边上。
        let mut place = |route: Route| {
            let front_mm = FORK_MM + 1 + draw.next(12_000);
            (route, 0, front_mm, draw.next(9) * 1_000)
        };
        let mut runs = [place(LEFT), place(MID), place(RIGHT)];
        if draw.next(2) == 0 {
            runs[2].2 = FORK_MM - draw.next(8_000);
        }
        let mut outcomes = Vec::new();
        for order in [[0, 1, 2], [2, 0, 1], [1, 2, 0]] {
            let mut scene = Scene::install(Arc::clone(&network), (), 100, 1);
            let mut all = true;
            for at in order {
                let run = runs[at];
                let (input, stations) = scene.input_on(run.0, 0, run.2, run.3);
                let mut world = reload(&scene, &scene.world.capture_snapshot().unwrap()).unwrap();
                let Ok(vehicle) = world.world.state.place_existing_active_vehicle(input) else {
                    // 车尾都还在共用边上而互相重叠。
                    all = false;
                    break;
                };
                for other in &scene.cars {
                    world.cars.push(Placed {
                        vehicle: other.vehicle,
                        stations: other.stations.clone(),
                    });
                }
                world.cars.push(Placed { vehicle, stations });
                let expected = world.accepted_by_scan(world.cars.len() - 1);
                let result = scene.spawn(run);
                // 已经驶过分流点的车辆之间，只有旁支关系会使放入被拒绝。
                let past = scene.cars.iter().all(|car| {
                    let state = scene.world.state.vehicle_state(car.vehicle).unwrap();
                    state.route_edge_index > 0
                });
                if past && run.2 > FORK_MM {
                    assert_eq!(result.is_ok(), expected, "{runs:?} {order:?}: {result:?}");
                } else {
                    assert!(expected || result.is_err(), "{runs:?} {order:?}");
                }
                if let Err(error) = result {
                    assert!(
                        matches!(
                            error,
                            SpawnError::UnsafeLeader { .. } | SpawnError::UnsafeFollower { .. }
                        ),
                        "{error:?}"
                    );
                    all = false;
                    break;
                }
                scene.index_is_current();
            }
            outcomes.push(all);
        }
        assert!(outcomes.iter().all(|all| *all == outcomes[0]), "{runs:?}");
        *if outcomes[0] {
            &mut accepted
        } else {
            &mut refused
        } += 1;
    }
    assert!(accepted > 100 && refused > 100, "{accepted} {refused}");
}

#[test]
fn spawning_replacing_and_leaving_parking_check_both_sides() {
    // 左侧车停在 9 m 处，车尾还没有让开。
    let front_mm = FORK_MM + 9_000;
    let network = compile_module(module(fan(vec![CAR])));
    for (mid_mm, refused) in [
        (10_000, Some("前车")),
        // 离分流点等距。
        (9_000, Some("前车")),
        (4_098, Some("后车")),
        // 左侧车的投影车尾恰在直行车的车头处。
        (4_097, None),
    ] {
        let mid_mm = FORK_MM + mid_mm;
        let place = |speed| {
            let mut scene = Scene::install(Arc::clone(&network), (), 100, 1);
            scene.place((MID, 0, mid_mm, speed));
            scene
        };
        let mut scene = place(0);
        let other = scene.cars[0].vehicle;
        let before = scene.world.capture_snapshot().unwrap().vehicles;
        assert_eq!(
            scene.spawn((LEFT, 0, front_mm, 0)).err(),
            refused.map(|side| match side {
                "前车" => SpawnError::UnsafeLeader { leader: other },
                _ => SpawnError::UnsafeFollower { follower: other },
            }),
            "{mid_mm}"
        );
        if refused.is_some() {
            assert_eq!(scene.world.capture_snapshot().unwrap().vehicles, before);
        }

        let mut scene = bench(fan(vec![CAR]), 100, 1, &[(RIGHT, 0, 139_000, 5_000)]);
        assert!(scene.until(10_000, |scene| scene.completed(0)).is_some());
        let old = scene.cars.remove(0).vehicle;
        scene.place((MID, 0, mid_mm, 0));
        let other = scene.cars[0].vehicle;
        let (input, _) = scene.input_on(LEFT, 0, front_mm, 0);
        assert_eq!(
            scene.world.replace_completed_vehicle(old, input).err(),
            refused.map(|side| match side {
                "前车" => ReplaceError::UnsafeLeader { leader: other },
                _ => ReplaceError::UnsafeFollower { follower: other },
            }),
            "{mid_mm}"
        );
        scene.index_is_current();

        let mut scene = place(0);
        let other = scene.cars[0].vehicle;
        let result = scene.leaves_parking(LEFT, FORK_MM + 9_000);
        scene.index_is_current();
        assert_eq!(
            result,
            match refused {
                Some("前车") => Err(ParkingError::LeavePhysicalOverlap { blocker: other }),
                Some(_) => Err(ParkingError::LeaveUnsafeFollower { follower: other }),
                None => Ok(()),
            },
            "{mid_mm}"
        );
    }

    // 只写明分支、没有写明共用边。
    let mut scene = Scene::install(Arc::clone(&network), (), 100, 1);
    assert_eq!(
        scene.leaves_parking(&LEFT[1..], 9_000),
        Err(ParkingError::BranchOriginMissing)
    );
    scene.leaves_parking(&LEFT[1..], 12_000).unwrap();

    // 间隙为正、第一拍来得及减速，但停不到前车之后。
    for (speed, allowed) in [(4_000, true), (5_000, false)] {
        let mut scene = Scene::install(Arc::clone(&network), (), 100, 1);
        scene.place((MID, 0, FORK_MM, speed));
        let result = scene.spawn((LEFT, 0, front_mm, 0));
        assert_eq!(result.is_ok(), allowed, "{speed}: {result:?}");
    }
}

/// 分流点之后有两条机动先走同一段：`VEER` 一直离直行较远，`BACK` 让开之后又靠近直行，再离开。
fn swaying() -> Network {
    let arcs = |turns: &[(f64, f64)]| -> Vec<(f64, f64)> {
        turns
            .iter()
            .flat_map(|&(degrees, side): &(f64, f64)| {
                let length_m = TURN_M * degrees.to_radians();
                [(length_m, side * TURN_M), (length_m, -side * TURN_M)]
            })
            .collect()
    };
    let aside = arcs(&[(30.0, 1.0)]);
    let aside_m: f64 = aside.iter().map(|(length_m, _)| length_m).sum();
    let split_m = aside_m + 5.0;
    let returning = arcs(&[(20.0, -1.0), (40.0, 1.0)]);
    let returned_m = split_m + returning.iter().map(|(length_m, _)| length_m).sum::<f64>();
    let veer = Curve {
        arcs: aside,
        ..Curve::straight([0.0, 0.0])
    };
    let back = Curve {
        pivot: split_m,
        origin: veer.at(split_m).0,
        heading: 0.0,
        arcs: returning,
    };
    Network {
        roads: vec![
            ("in", -60.0, 0.0),
            ("mid-out", 40.0, 100.0),
            ("veer-out", split_m + 5.0, split_m + 65.0),
            ("back-out", returned_m, returned_m + 60.0),
        ],
        links: Vec::new(),
        turns: vec![
            ("mid", 0.0, 40.0),
            ("veer", 0.0, split_m),
            ("veer-on", split_m, split_m + 5.0),
            ("veer-back", split_m, returned_m),
        ],
        paths: vec![
            path("mid-path", &["in", "mid", "mid-out"], &[]),
            path("veer-path", VEER, &[]),
            path("back-path", BACK, &[]),
        ],
        streams: Vec::new(),
        gap_ms: (8_000, 500),
        profiles: vec![CAR],
        parking: vec![("veer-out", 40.0), ("back-out", 40.0)],
        curves: vec![
            ("veer", veer.clone()),
            ("veer-on", veer.clone()),
            ("veer-out", veer),
            ("veer-back", back.clone()),
            ("back-out", back),
        ],
    }
}

const VEER: Route = &["in", "veer", "veer-on", "veer-out"];
const BACK: Route = &["in", "veer", "veer-back", "back-out"];

#[test]
fn rebinding_must_not_change_what_other_vehicles_see() {
    let mismatch = Err(ParkingError::RebindBodyFootprintMismatch);
    let check = |network: &Arc<SharedNetworkRevision>,
                 (from, from_road): (Route, &str),
                 (to, to_road): (Route, &str),
                 front_mm: u32,
                 expected: Result<(), ParkingError>| {
        let mut scene = Scene::install(Arc::clone(network), (), 100, 1);
        scene.place((from, 0, front_mm, 0));
        scene.reserve(0, from, from_road);
        let result = scene.rebind(0, to, to_road);
        if from == VEER || from == BACK {
            // 两条不同机动共用在途边，不能仅凭分流占用已经消退放行。
            assert!(
                matches!(
                    result,
                    Err(ParkingError::VehicleDesign(
                        crate::VehicleDesignError::ChangedOccurrence(_)
                    ))
                ),
                "{result:?}"
            );
        } else {
            assert_eq!(result, expected, "{from:?} {front_mm}");
        }
        scene.index_is_current();
        for _ in 0..20 {
            scene.step_gently();
            scene.index_is_current();
        }
    };

    // 只换已经驶过的中间边。车尾对另一条分支让开之后可以换。
    let (mut network, _) = rejoining(12.0);
    network.parking = [("joined", 40.0), ("away-on", 40.0), ("away-left", 40.0)].to_vec();
    let network = compile_module(module(network));
    for (from, to) in [(DIRECT, DETOUR), (DETOUR, DIRECT)] {
        let scene = Scene::install(Arc::clone(&network), (), 100, 1);
        let release_mm = scene.relation("in", "away", from[1])[0].max(9_000);
        for (rear_mm, expected) in [(release_mm - 100, mismatch), (release_mm + 100, Ok(()))] {
            let front_mm = FORK_MM + rear_mm + CAR_MM;
            check(
                &network,
                (from, "joined"),
                (to, "joined"),
                front_mm,
                expected,
            );
        }
    }
    // 前方不远处的分叉改变让开位置；还没有驶过分流点时可以换。
    let (on, left) = ((AWAY, "away-on"), (AWAY_LEFT, "away-left"));
    check(&network, on, left, FORK_MM + 2_000, mismatch);
    check(&network, left, on, FORK_MM + 2_000, mismatch);
    check(&network, on, left, FORK_MM - 2_000, Ok(()));

    // 分叉在关系涉及的路段之后。
    let mut far = fan(vec![CAR]);
    far.parking = vec![("left-on", 20.0), ("left-off", 20.0)];
    let far = compile_module(module(far));
    let (on, off): (Route, Route) = (&["in", "left", "left-on"], &["in", "left", "left-off"]);
    check(
        &far,
        (on, "left-on"),
        (off, "left-off"),
        FORK_MM + 2_000,
        Ok(()),
    );

    // 按一条路线已经让开，按另一条还会再靠近直行。
    let swaying = compile_module(module(swaying()));
    let clearance = |route: Route| {
        let mut scene = Scene::install(Arc::clone(&swaying), (), 100, 1);
        let (input, _) = scene.input_on(route, 0, 1, 0);
        let read = scene.world.state.read_view();
        let route = read.compiled_route(input.route()).unwrap();
        (FORK_MM..FORK_MM + 60_000)
            .find(|front_mm| {
                let hop = route.cursor_before(i64::from(*front_mm));
                let start_mm = route.mileage_mm(hop as u32, 0).unwrap();
                let progress_mm = (i64::from(*front_mm) - start_mm) as u32;
                let body = Body::new(route, hop as u32, progress_mm, CAR_MM).unwrap();
                *front_mm > FORK_MM + CAR_MM && body.open_points().next().is_none()
            })
            .unwrap()
    };
    let (veer_mm, back_mm) = (clearance(VEER), clearance(BACK));
    assert!(veer_mm < FORK_MM + 13_000 && back_mm > FORK_MM + 20_000);
    let (veer, back) = ((VEER, "veer-out"), (BACK, "back-out"));
    check(&swaying, veer, back, veer_mm, mismatch);
    check(&swaying, back, veer, veer_mm, mismatch);
}

#[test]
fn repeated_rebinding_does_not_grow_the_branch_index() {
    let mut network = fan(vec![CAR]);
    network.parking = vec![("left-on", 20.0), ("left-off", 20.0)];
    let on: Route = &["in", "left", "left-on"];
    let off: Route = &["in", "left", "left-off"];
    // 重绑的车辆在两条共用边的链表里都有同伴，登记次序在它前后的都有。
    let runs = [
        (MID, 0, FORK_MM + 8_000, 0),
        (on, 0, FORK_MM + 2_000, 0),
        (RIGHT, 0, FORK_MM + 9_000, 0),
        (on, 0, FORK_MM + 82_000, 0),
    ];
    let mut scene = bench(network, 100, 1, &runs);
    scene.reserve(1, on, "left-on");
    let targets = [(off, "left-off"), (on, "left-on")].map(|(route, road)| {
        let handle = scene.input_on(route, 0, FORK_MM, 0).0.route();
        (handle, route, road)
    });
    scene.world.state.ensure_current_occupancy().unwrap();
    let size = |scene: &Bench| {
        let branches = &scene.world.state.derived.occupancy.branches;
        (branches.record_len(), branches.fingerprint().len())
    };
    let first = size(&scene);
    assert_eq!(first, (4, 4));
    let mut retained = 0;
    for round in 0..400 {
        let (handle, route, road) = targets[round % 2];
        scene.rebind_on(1, handle, route, road).unwrap();
        assert_eq!(size(&scene), first, "{round}");
        let bytes = scene
            .world
            .state
            .derived
            .occupancy
            .branches
            .retained_logical_bytes();
        // 第一次重绑可以扩容，此后不再增长。
        assert!(round == 0 || bytes == retained, "{round}");
        retained = bytes;
    }
    scene.index_is_current();
}

#[test]
fn rebinding_to_a_fork_ahead_needs_room_behind_the_new_leader() {
    let mut network = fan(vec![CAR]);
    network.parking = vec![("mid", 40.0), ("right", 40.0)];
    let network = compile_module(module(network));
    // 前车对右侧已经让开，对直行还没有。
    let scene = Scene::install(Arc::clone(&network), (), 100, 1);
    let rear_mm = scene.relation("in", "right", "left")[0] + 100;
    assert!(rear_mm < scene.relation("in", "mid", "left")[0]);
    for (speed, expected) in [
        (5_000, Ok(())),
        (8_000, Err(ParkingError::RebindBodyFootprintMismatch)),
    ] {
        let mut scene = Scene::install(Arc::clone(&network), (), 100, 1);
        scene.place((LEFT, 0, FORK_MM + rear_mm + CAR_MM, 0));
        scene.place((RIGHT, 0, FORK_MM - 3_000, speed));
        scene.reserve(1, RIGHT, "right");
        assert_eq!(scene.branch_gap(1, 0), None);
        assert_eq!(scene.rebind(1, MID, "mid"), expected, "{speed}");
        assert_eq!(scene.branch_gap(1, 0).is_some(), expected.is_ok());
        scene.index_is_current();
    }
}

#[test]
fn wider_road_design_may_relate_vehicles_again() {
    let wide = Profile {
        width_m: 2.6,
        ..CAR
    };
    let same = || fan(vec![CAR, CAR]);
    let wider = || fan(vec![CAR, CAR, wide]);
    // 左侧车在来源修订中恰好让开。
    let scene = bench(same(), 100, 1, &[]);
    let rear_mm = scene.relation("in", "mid", "left")[0];
    let scene = bench(wider(), 100, 1, &[]);
    let [clearance_mm, advance_mm] = scene.relation("in", "mid", "left");
    assert!(clearance_mm > rear_mm);
    let left = (LEFT, 0, FORK_MM + rear_mm + CAR_MM, 0);
    let gap = |gap_mm: u32, speed| (MID, 0, FORK_MM + rear_mm - advance_mm - gap_mm, speed);
    let cases: [(&str, Vec<Run>, Option<u32>); 6] = [
        (
            "投影间隙为负",
            vec![left, (MID, 0, left.2 - 100, 0)],
            Some(1),
        ),
        (
            "第一拍可行，但停不住",
            vec![left, gap(3_000, 4_000)],
            Some(1),
        ),
        ("间隙足够", vec![left, gap(3_000, 2_000)], None),
        (
            "三辆中只有一辆不能接受",
            vec![
                left,
                (RIGHT, 0, FORK_MM - 5_000, 2_000),
                (MID, 0, left.2 - 100, 0),
            ],
            Some(2),
        ),
        (
            "路线没有写明共用边",
            vec![(&LEFT[1..], 0, rear_mm + CAR_MM, 0)],
            Some(0),
        ),
        ("来自共用边之前", vec![(LEFT, 0, left.2, 0)], None),
    ];
    for (name, cars, refused) in cases {
        let (mut scene, revision) = revise(same(), wider(), &cars);
        let switch = |scene: &mut Bench, revision: &Revision| {
            let transaction = scene.prepare(revision).unwrap();
            transaction.commit(&mut scene.world).map(|_| ())
        };
        let before = scene.world.capture_snapshot().unwrap();
        let result = switch(&mut scene, &revision);
        assert_eq!(
            result.err(),
            refused.map(|vehicle| CutoverError::VehicleRevalidationFailed { vehicle }),
            "{name}"
        );
        if refused.is_some() {
            assert_eq!(scene.world.capture_snapshot().unwrap(), before, "{name}");
            // 车辆驶离后切换成功。
            for _ in 0..80 {
                scene.step();
            }
            switch(&mut scene, &revision).unwrap();
        }
        scene.index_is_current();
        assert!(scene.finishes(), "{name}");
    }
}

#[test]
fn unchanged_relations_are_not_checked_again() {
    // 间隙只有 1 m、后车已经停不住的两辆：恢复和仅改变提前间隙的切换都照常成立。
    let scene = bench(fan(vec![CAR]), 100, 1, &[]);
    let [_, advance_mm] = scene.relation("in", "mid", "left");
    let cars = [
        (LEFT, 0, FORK_MM + 3_000 + CAR_MM, 0),
        (MID, 0, FORK_MM + 2_000 - advance_mm, 5_000),
    ];
    let mut target = fan(vec![CAR]);
    target.gap_ms.0 += 1;
    let (mut scene, revision) = revise(fan(vec![CAR]), target, &cars);
    assert_eq!(scene.branch_gap(1, 0), Some(1_000));
    assert!(!scene.accepted_by_scan(1));
    let mut restored = reload(&scene, &scene.world.capture_snapshot().unwrap()).unwrap();
    let transaction = scene.prepare(&revision).unwrap();
    let _ = transaction.commit(&mut scene.world).unwrap();
    scene.step();
    restored.step();
}
