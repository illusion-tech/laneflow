//! 联合设计 §6.6：授权时略过旁支前车的四项条件，以及授权之后的空间保障。
//!
//! 直行、左转、右转共用入口车道。左转前车的冲突段在 `clear_m` 处结束，它获准后须能到达车尾让开的位置，
//! 直行的后车才能略过它。

use super::*;

pub(super) const THRU: Route = &["in", "thru", "thru-out"];
pub(super) const LEFT: Route = &["in", "left", "left-out"];
pub(super) const RIGHT: Route = &["in", "right", "right-out"];
/// 直行的冲突段到 12 m 为止，清空须到达 16.5 m。
pub(super) const THRU_CLEAR_MM: u32 = 12_000;

pub(super) struct Passing {
    /// 左转在路口内的长度，也是汇入点的里程（米）。
    pub(super) left_m: f64,
    /// 左转冲突段的结束里程；没有冲突段时左转不需要预约。
    pub(super) clear_m: Option<f64>,
    /// 从别处汇入哪条出口道路。
    pub(super) side: Option<&'static str>,
    /// 左转在汇入点处还有一道 Gate。
    pub(super) gate: bool,
    pub(super) parking: Vec<(&'static str, f64)>,
    /// 左转和右转的转弯半径（米）。
    pub(super) radius_m: f64,
}

impl Passing {
    pub(super) fn new(clear_mm: u32) -> Self {
        Self {
            left_m: 12.0,
            clear_m: Some(f64::from(clear_mm) / 1_000.0),
            side: None,
            gate: false,
            parking: Vec::new(),
            radius_m: TURN_M,
        }
    }

    pub(super) fn network(self) -> Network {
        let Self {
            left_m,
            clear_m,
            side,
            gate,
            parking,
            radius_m,
        } = self;
        let left = Curve::turn(0.0, radius_m);
        let right = Curve::turn(0.0, -radius_m);
        let mut network = Network {
            roads: vec![
                ("in", -60.0, 0.0),
                ("thru-out", 20.0, 80.0),
                ("left-out", left_m, left_m + 60.0),
                ("right-out", left_m, left_m + 60.0),
                ("cross-in", -60.0, 0.0),
                ("cross-out", 20.0, 80.0),
            ],
            links: Vec::new(),
            turns: vec![
                ("thru", 0.0, 20.0),
                ("left", 0.0, left_m),
                ("right", 0.0, left_m),
                ("cross", 0.0, 20.0),
            ],
            paths: vec![
                path("thru-path", THRU, &[0]),
                path("left-path", LEFT, if gate { &[0, 1] } else { &[0] }),
                path("right-path", RIGHT, &[0]),
                path("cross-path", &["cross-in", "cross", "cross-out"], &[0]),
            ],
            streams: vec![
                stream(
                    "thru-a",
                    "thru-path",
                    "thru-zone",
                    ((1, 8.0), (1, 12.0)),
                    &[],
                ),
                stream(
                    "cross-a",
                    "cross-path",
                    "thru-zone",
                    ((1, 1.0), (1, 2.0)),
                    &[],
                ),
            ],
            gap_ms: (8_000, 500),
            profiles: vec![CAR],
            parking,
            curves: vec![
                ("left", left.clone()),
                ("left-out", left.clone()),
                ("right", right.clone()),
                ("right-out", right.clone()),
            ],
        };
        if let Some(clear_m) = clear_m {
            network.streams.extend([
                stream(
                    "left-a",
                    "left-path",
                    "left-zone",
                    ((1, 1.0), (1, clear_m)),
                    &[],
                ),
                stream(
                    "cross-b",
                    "cross-path",
                    "left-zone",
                    ((1, 3.0), (1, 4.0)),
                    &[],
                ),
            ]);
        }
        if let Some(exit) = side {
            let (origin, heading) = if exit == "left-out" { left } else { right }.at(left_m);
            let onto = Curve {
                pivot: left_m,
                origin,
                heading,
                arcs: Vec::new(),
            };
            let edges: Route = if exit == "left-out" {
                &["side-in", "side", "left-out"]
            } else {
                &["side-in", "side", "right-out"]
            };
            network
                .roads
                .push(("side-in", left_m - 80.0, left_m - 20.0));
            network.turns.push(("side", left_m - 20.0, left_m));
            network.paths.push(path("side-path", edges, &[]));
            network
                .curves
                .extend([("side-in", onto.clone()), ("side", onto)]);
        }
        network
    }
}

/// 左转在路口内的长度为 `left_m` 时，直行对左转的让开位置。采样点不同，结果可以差 1 mm。
pub(super) fn clearance_mm(left_m: f64) -> u32 {
    let network = Passing {
        left_m,
        ..Passing::new(6_000)
    };
    bench(network.network(), 100, 1, &[]).relation("in", "thru", "left")[0]
}

/// 使汇入点在左转车清空所需的位置之后 `beyond_mm` 处。返回左转在路口内的长度和让开位置。
pub(super) fn merge_beyond(beyond_mm: u32) -> (f64, u32) {
    let mut clearance = 6_000;
    for _ in 0..10 {
        let left_mm = clearance + CAR_MM + beyond_mm;
        // 弧长向下取整到毫米，多给不足 1 mm 的一段。
        let left_m = f64::from(left_mm) / 1_000.0 + 0.000_4;
        let next = clearance_mm(left_m);
        if next == clearance {
            let network = Passing {
                left_m,
                ..Passing::new(clearance)
            };
            let scene = bench(network.network(), 100, 1, &[FROM_STOP]);
            assert_eq!(scene.cars[LEADER].stations[2], FORK_MM + left_mm);
            return (left_m, clearance);
        }
        clearance = next;
    }
    panic!("让开位置随左转长度来回变化")
}

/// 车尾停在所需位置之后不超过这么远时，静止的车辆差 1 mm 到不了那里。
pub(super) fn rest_limit_mm(delta_ms: u64) -> u32 {
    let scene = bench(Passing::new(6_000).network(), delta_ms, 1, &[]);
    let revision = scene.world.revision();
    let traffic = revision.traffic();
    let profile = traffic
        .relations()
        .vehicle_profile(VehicleProfileOrdinal::from_raw(0))
        .unwrap();
    let speed_limit =
        traffic.lane_speed_limits_millimetres_per_second()[scene.edge("left").index()];
    let rests =
        |gap_mm| rests_behind_leader(profile, speed_limit, gap_mm, 999, delta_ms as f32 / 1_000.0);
    (0..10_000).rfind(|gap_mm| rests(*gap_mm)).unwrap() as u32 - 1
}

pub(super) const LEADER: usize = 0;

impl Bench {
    /// 左转前车驶出约 8 m 后，在停止线放一辆静止的直行车，返回它的下标。左转车这时还没有让开。
    pub(super) fn meets(&mut self, route: Route) -> usize {
        let away = |scene: &mut Self| scene.front_mm(LEADER) >= FORK_MM + 7_500;
        assert!(self.until(20_000, away).is_some());
        self.place((route, 0, STOP_MM, 0));
        let subject = self.cars.len() - 1;
        assert!(self.branch_gap(subject, LEADER).is_some());
        subject
    }

    /// 直行车在左转车让开之前是否获准。左转车让开之后，直行车都能清空。
    pub(super) fn passes(&mut self, route: Route) -> bool {
        let subject = self.meets(route);
        let mut passed = false;
        let decided = self.until(20_000, |scene| {
            passed = scene.granted(subject);
            passed || scene.completed(LEADER) || scene.branch_gap(subject, LEADER).is_none()
        });
        // 左转车停在让开位置之前时一直没有结果。
        assert!(!passed || decided.is_some());
        if decided.is_some() {
            let done = self.until(60_000, |scene| scene.completed(subject));
            assert!(done.is_some());
        }
        passed
    }
}

/// 左转前车从停止线起步。初速度使它在 1,000 ms 的步长下也有一拍停在让开位置之前。
pub(super) const FROM_STOP: Run = (LEFT, 0, STOP_MM, 500);

#[test]
fn a_leader_is_passed_only_if_it_clears_without_help() {
    let clearance = clearance_mm(12.0);
    let target_mm = clearance + CAR_MM;
    for delta_ms in [4, 100, 1_000] {
        let limit_mm = rest_limit_mm(delta_ms);
        for (room_mm, passed) in [
            (limit_mm, false),
            (limit_mm + 1, true),
            (limit_mm + 3_000, true),
        ] {
            let station_mm = target_mm + room_mm + CAR_MM;
            let network = Passing {
                parking: vec![("left-out", f64::from(station_mm - 12_000) / 1_000.0)],
                ..Passing::new(clearance)
            };
            let cars = [FROM_STOP, (LEFT, 0, FORK_MM + station_mm, 0)];
            let mut scene = bench(network.network(), delta_ms, 1, &cars);
            scene.stop_at(1, station_mm - 12_000);
            assert_eq!(scene.passes(THRU), passed, "{delta_ms} ms, {room_mm} mm");
            assert_eq!(scene.front_mm(1), FORK_MM + station_mm);
            let target = crate::ParkingTarget::VirtualPool(FACILITY);
            scene
                .world
                .cancel_parking(scene.cars[1].vehicle, target)
                .unwrap();
            assert!(scene.finishes());
        }
    }
}

#[test]
fn a_leader_that_rests_just_short_of_its_clearance_is_never_passed() {
    // 左转车的下游净空恰好够用而队尾一直不动：它停在让开位置之前几毫米，并一直持有预约。
    let clearance = clearance_mm(12.0);
    let station_mm = clearance + CAR_MM + MIN_GAP_MM + CAR_MM;
    for delta_ms in [4, 100, 1_000] {
        let network = Passing {
            parking: vec![("left-out", f64::from(station_mm - 12_000) / 1_000.0)],
            ..Passing::new(clearance)
        };
        let cars = [FROM_STOP, (LEFT, 0, FORK_MM + station_mm, 0)];
        let mut scene = bench(network.network(), delta_ms, 1, &cars);
        scene.stop_at(1, station_mm - 12_000);
        let subject = scene.meets(THRU);
        for _ in 0..20_000 / delta_ms {
            scene.step_gently();
            assert!(!scene.granted(subject));
        }
        assert!(scene.holds(LEADER) && scene.speed_mm_s(LEADER) == 0);
        let short_mm = FORK_MM + clearance + CAR_MM - scene.front_mm(LEADER);
        assert!((1..20).contains(&short_mm), "{delta_ms} ms: {short_mm}");
        assert_eq!(scene.front_mm(subject), STOP_MM);
        // 队尾前移之后可以略过，不必等左转车让开。
        let target = crate::ParkingTarget::VirtualPool(FACILITY);
        scene
            .world
            .cancel_parking(scene.cars[1].vehicle, target)
            .unwrap();
        assert!(scene.finishes());
    }
}

#[test]
fn a_leader_that_joined_another_vehicle_is_passed_once_that_one_has_moved_on() {
    // 左转较缓，两辆左转车依次跟入，都在让开之前驶过停止线。
    let gentle = |clear_mm| Passing {
        left_m: 24.0,
        radius_m: 120.0,
        ..Passing::new(clear_mm)
    };
    let clearance = bench(gentle(6_000).network(), 100, 1, &[]).relation("in", "thru", "left")[0];
    let target_mm = i64::from(FORK_MM + clearance + CAR_MM);
    for delta_ms in [4, 100] {
        let limit_mm = i64::from(rest_limit_mm(delta_ms));
        let cars = [(LEFT, 0, STOP_MM - 6_500, 0), (LEFT, 0, STOP_MM, 0)];
        let mut scene = bench(gentle(clearance).network(), delta_ms, 1, &cars);
        let subject = scene.meets(THRU);
        let mut waited = false;
        loop {
            // 链中前一辆车当作停在拍初的位置。
            let room_mm = i64::from(scene.front_mm(1) - CAR_MM) - target_mm;
            assert!(scene.holds(LEADER) && scene.branch_gap(subject, LEADER).is_some());
            scene.step_gently();
            assert_eq!(scene.granted(subject), room_mm > limit_mm, "{room_mm}");
            if scene.granted(subject) {
                break;
            }
            waited |= scene.holds(1);
        }
        assert!(waited);
        assert!(scene.finishes());
    }
}

#[test]
fn a_vehicle_behind_the_leader_may_stop_on_the_third_branch() {
    let clearance = clearance_mm(8.0);
    // 右转车跟在左转车后面驶入第三条分支再停下。它不需要预约，所以直行车不能略过它，只能等它让开。
    for (beyond_mm, clears) in [(-100, false), (100, true)] {
        let short = |parking| Passing {
            left_m: 8.0,
            parking,
            ..Passing::new(clearance)
        };
        let scene = bench(short(Vec::new()).network(), 100, 1, &[]);
        let released_mm = scene.relation("in", "thru", "right")[0] + CAR_MM;
        let station_mm = released_mm.checked_add_signed(beyond_mm).unwrap() - 8_000;
        let network = short(vec![("right-out", f64::from(station_mm) / 1_000.0)]);
        let cars = [
            FROM_STOP,
            (RIGHT, 0, STOP_MM - 6_500, 0),
            (THRU, 0, STOP_MM - 13_000, 0),
        ];
        let mut scene = bench(network.network(), 100, 1, &cars);
        scene.stop_at_on(1, 2, station_mm);
        for _ in 0..300 {
            scene.step_gently();
            assert!(!scene.granted(2) || scene.branch_gap(2, 1).is_none());
        }
        assert_eq!(scene.front_mm(1), FORK_MM + 8_000 + station_mm);
        assert_eq!(scene.completed(2), clears);
        let target = crate::ParkingTarget::VirtualPool(FACILITY);
        scene
            .world
            .cancel_parking(scene.cars[1].vehicle, target)
            .unwrap();
        assert!(scene.finishes());
    }
}

#[test]
fn a_leader_is_passed_only_after_its_rear_leaves_the_shared_edge() {
    let mut scene = bench(
        Passing::new(clearance_mm(12.0)).network(),
        4,
        1,
        &[FROM_STOP],
    );
    let (input, stations) = scene.input_on(THRU, 0, STOP_MM - CAR_MM, 0);
    let mut seen = [false; 2];
    while scene.front_mm(LEADER) < FORK_MM + CAR_MM + 100 {
        scene.step();
        if scene.front_mm(LEADER) < FORK_MM + 1_000 {
            continue;
        }
        // 直行车所需的位置在 16.5 m；左转车满足其余各项条件。
        let rear_mm = i64::from(scene.front_mm(LEADER)) - i64::from(FORK_MM + CAR_MM);
        let subject = scene
            .world
            .state
            .place_existing_active_vehicle(input)
            .unwrap();
        scene.world.state.ensure_current_occupancy().unwrap();
        let read = scene.world.state.read_view();
        let required = crate::DownstreamRoutePoint::new(1, THRU_CLEAR_MM + CAR_MM, 0).unwrap();
        let state = read.vehicle_state(subject).unwrap();
        assert_eq!(
            read.branch_leaders_leave_room(&state, required, MIN_GAP_MM),
            Some(rear_mm >= 0),
            "{rear_mm}"
        );
        seen[usize::from(rear_mm >= 0)] = true;
        scene.world.despawn_vehicle(subject).unwrap();
    }
    assert_eq!((seen, stations[1]), ([true; 2], STOP_MM));
}

#[test]
fn a_leader_is_passed_only_with_a_reservation_that_reaches_its_clearance() {
    let clearance = clearance_mm(12.0);
    for (clear_mm, passed) in [
        (None, false),
        (Some(clearance - 1), false),
        (Some(clearance), true),
    ] {
        let network = Passing {
            clear_m: clear_mm.map(|clear_mm| f64::from(clear_mm) / 1_000.0),
            ..Passing::new(clearance)
        };
        let mut scene = bench(network.network(), 100, 1, &[FROM_STOP]);
        assert_eq!(scene.passes(THRU), passed, "{clear_mm:?}");
    }
}

#[test]
fn a_merge_ahead_of_the_leader_counts_as_a_stopped_vehicle() {
    let limit_mm = rest_limit_mm(100);
    let passes = |side, (left_m, clearance)| {
        let network = Passing {
            left_m,
            side,
            ..Passing::new(clearance)
        };
        bench(network.network(), 100, 1, &[FROM_STOP]).passes(THRU)
    };
    // 汇入点在授权终点之后的下一条边上。
    assert!(!passes(Some("left-out"), merge_beyond(limit_mm)));
    assert!(passes(Some("left-out"), merge_beyond(limit_mm + 1)));
    // 没有其他来路，或汇入点在第三条分支上。
    assert!(passes(None, merge_beyond(limit_mm)));
    assert!(passes(Some("right-out"), merge_beyond(limit_mm)));
    // 车头已经驶过汇入点。
    assert!(passes(Some("left-out"), (7.5, clearance_mm(7.5))));
}

#[test]
fn a_leader_may_stop_exactly_where_it_has_cleared() {
    // 下一道 Gate 恰在让开所需的位置。
    let (left_m, clearance) = merge_beyond(0);
    let network = Passing {
        left_m,
        gate: true,
        ..Passing::new(clearance)
    };
    let mut scene = bench(network.network(), 100, 1, &[FROM_STOP]);
    assert!(scene.passes(THRU));
    // 停车位置恰在那里。
    let clearance = clearance_mm(10.0);
    let station_mm = clearance + CAR_MM - 10_000;
    let network = Passing {
        left_m: 10.0,
        parking: vec![("left-out", f64::from(station_mm) / 1_000.0)],
        ..Passing::new(clearance)
    };
    let mut scene = bench(network.network(), 100, 1, &[FROM_STOP]);
    scene.stop_at_on(LEADER, 2, station_mm);
    assert!(scene.passes(THRU));
    assert_eq!(scene.front_mm(LEADER), FORK_MM + clearance + CAR_MM);
}

/// 左转车让开后可以驶回直行的路线。`need_grant` 时须再取得一次预约。
pub(super) fn returning(clear_mm: u32, thru_clear_m: f64, need_grant: bool) -> (Network, u32) {
    let degrees = 45.0_f64;
    let arc_m = TURN_M * degrees.to_radians();
    let join_m = 4.0 * TURN_M * libm::sin(degrees.to_radians());
    let detour = Curve {
        arcs: vec![(arc_m, TURN_M), (2.0 * arc_m, -TURN_M), (arc_m, TURN_M)],
        ..Curve::straight([0.0, 0.0])
    };
    let off = Curve {
        pivot: 4.0 * arc_m,
        origin: [join_m, 0.0],
        heading: 0.0,
        arcs: vec![(15.0, -TURN_M)],
    };
    let clear_m = f64::from(clear_mm) / 1_000.0;
    let mut network = Network {
        roads: vec![
            ("in", -60.0, 0.0),
            ("loop", 7.0, 4.0 * arc_m),
            ("off", 4.0 * arc_m, 4.0 * arc_m + 60.0),
            ("joined", join_m, join_m + 60.0),
            ("cross-in", -60.0, 0.0),
            ("cross-out", 20.0, 80.0),
        ],
        links: vec![("loop", "joined"), ("loop", "off")],
        turns: vec![
            ("left", 0.0, 7.0),
            ("thru", 0.0, join_m),
            ("cross", 0.0, 20.0),
        ],
        paths: vec![
            path("left-path", &["in", "left", "loop"], &[0]),
            path("thru-path", &["in", "thru", "joined"], &[0]),
            path("cross-path", &["cross-in", "cross", "cross-out"], &[0]),
            path("off-path", &["loop", "off"], &[0]),
            path("back-path", &["loop", "joined"], &[0]),
        ],
        streams: vec![
            stream(
                "thru-a",
                "thru-path",
                "thru-zone",
                ((1, 8.0), (1, thru_clear_m)),
                &[],
            ),
            stream(
                "cross-a",
                "cross-path",
                "thru-zone",
                ((1, 1.0), (1, 2.0)),
                &[],
            ),
            stream(
                "left-a",
                "left-path",
                "left-zone",
                ((1, 1.0), (1, clear_m)),
                &[],
            ),
            stream(
                "cross-b",
                "cross-path",
                "left-zone",
                ((1, 3.0), (1, 4.0)),
                &[],
            ),
        ],
        gap_ms: (8_000, 500),
        profiles: vec![CAR],
        parking: Vec::new(),
        curves: vec![("left", detour.clone()), ("loop", detour), ("off", off)],
    };
    if need_grant {
        network.streams.extend([
            stream(
                "back-a",
                "back-path",
                "back-zone",
                ((1, 1.0), (1, 2.0)),
                &[],
            ),
            stream(
                "cross-c",
                "cross-path",
                "back-zone",
                ((1, 5.0), (1, 6.0)),
                &[],
            ),
        ]);
    }
    (network, (join_m * 1_000.0).round() as u32)
}

#[test]
fn a_leader_that_may_soon_return_to_the_route_is_not_passed() {
    let route: Route = &["in", "thru", "joined"];
    let limit_mm = rest_limit_mm(100);
    let clear_mm =
        bench(returning(6_000, 12.0, false).0, 100, 1, &[]).relation("in", "thru", "left")[0];
    let back: Route = &["in", "left", "loop", "joined"];
    let off: Route = &["in", "left", "loop", "off"];
    for (leader, slack_mm, need_grant, passed) in [
        // 登记的路线驶回，或只是可以驶回，结论相同。
        (back, limit_mm, false, false),
        (off, limit_mm, false, false),
        (back, limit_mm + 1, false, true),
        (off, limit_mm + 1, false, true),
        // 驶回之前须重新取得预约。
        (back, limit_mm, true, true),
    ] {
        // 直行清空所需的位置离汇入点恰有 `slack_mm`。
        let (_, join_mm) = returning(clear_mm, 12.0, need_grant);
        let thru_clear_m = f64::from(join_mm - slack_mm - CAR_MM) / 1_000.0;
        let (network, _) = returning(clear_mm, thru_clear_m, need_grant);
        let mut scene = bench(network, 100, 1, &[(leader, 0, STOP_MM, 500)]);
        assert_eq!(
            scene.passes(route),
            passed,
            "{leader:?} {slack_mm} {need_grant}"
        );
        assert!(scene.finishes());
    }
}

#[test]
fn room_beyond_the_finite_window_is_not_taken_as_free() {
    // 前车紧贴在前方；没有前车时只有 `u32` 能表示的窗口可以证明空间足够。
    let front_mm = STOP_MM - 20_000;
    let ahead = (THRU, 0, front_mm + CAR_MM + 1_000, 0);
    let network = compile_module(module(Passing::new(clearance_mm(12.0)).network()));
    for (runs, free) in [
        (vec![(THRU, 0, front_mm, 0), ahead], false),
        (vec![(THRU, 0, front_mm, 0)], true),
    ] {
        let mut scene = Scene::install(Arc::clone(&network), (), 100, 1);
        for run in runs {
            scene.place(run);
        }
        scene.world.state.ensure_current_occupancy().unwrap();
        let state = scene.state(0);
        let read = scene.world.state.read_view();
        let leaves_room = |distance_mm: i64, gap_mm: u32| {
            let progress_mm = u32::try_from(i64::from(state.progress_mm) + distance_mm).unwrap();
            let required =
                crate::DownstreamRoutePoint::new(state.route_edge_index, progress_mm, 0).unwrap();
            read.leaders_leave_room(&state, required, gap_mm).unwrap()
        };
        // 所需位置在前方 10 mm，查询窗口是 `间距 + 9`。
        for (gap_mm, expected) in [
            (u32::MAX - 10, free),
            (u32::MAX - 9, free),
            (u32::MAX - 8, false),
            (u32::MAX, false),
        ] {
            assert_eq!(leaves_room(10, gap_mm), expected, "{free} {gap_mm}");
        }
        // 车头已经越过所需位置和其后的间距，前车不再有关。
        assert!(leaves_room(-10, 9));
        assert!(leaves_room(-10, 10));
        assert!(leaves_room(-10, 1_010));
        assert_eq!(leaves_room(-10, 1_011), free);
    }
}
