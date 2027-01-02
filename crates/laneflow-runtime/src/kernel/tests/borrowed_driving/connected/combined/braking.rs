//! 借道进口与相邻普通车道。两条车道都从路口 A 通向 B，里程原点相同。
//! 只在 B 的进口横移，借道路线绕行后从 B 直行离开。
use super::*;

#[path = "later_queue.rs"]
mod later_queue;

fn crossing(
    w: &mut TrafficWorld,
    t: &Trial,
    inbound: bool,
    car: u32,
    travel: (u32, u32, u64, f64),
) -> crate::RouteHandoffRequest {
    let (from, to) = if inbound { (10, 2) } else { (2, 10) };
    let visits: &[usize] = if to == 2 { &[2, 4, 6, 0, 9] } else { &[10] };
    let mut path = Route::through(t, visits.iter().copied()).edges;
    path.insert(0, t.paths()[from].route_edges()[0]);
    let edges = path
        .iter()
        .map(|&edge| w.revision().identity().ordinal(edge).unwrap())
        .collect::<Vec<_>>();
    let mut window = windows::window(w, edges[0], 0);
    window.stations_mm = [27_000, 57_000];
    let route = w
        .register_route(RouteRegisterInput::new(edges).with_handoffs(vec![window]))
        .unwrap();
    let (front, speed, span, cap) = travel;
    let vehicle = spawn(w, route, car, front, speed);
    let rear = u64::from(front - 3_750);
    crate::RouteHandoffRequest {
        vehicle,
        route,
        revision: w.revision().network_revision(),
        source_index: 0,
        station_window_mm: [15_000, 85_000],
        rear_stations_mm: [rear, rear + span],
        speed_m_s: cap,
        limits: laneflow_static_network::vehicle::GeometryWorkLimits::STANDARD,
    }
}

fn install(t: &Trial, fleet: test_profiles::Profiles, workers: u32) -> TrafficWorld {
    let mut binding = input(t, fleet, workers);
    binding.config = demand::queue_config();
    TrafficWorld::install(revisions::handoff_input(binding)).unwrap()
}

#[test]
fn passing_a_slow_bus_and_entering_with_long_headway_use_one_corridor() {
    let t = compile(&network());
    for (front, speed) in [(54_000, 300), (52_000, 600), (52_000, 1_000), (0, 0)] {
        let inbound = front == 0;
        let fleet = if inbound {
            let mut car = test_profiles::car("car", "motor");
            car.iidm.time_headway_seconds = 12.;
            test_profiles::compile(MODULE, &[car])
        } else {
            fleet_at_speed(Some(f64::from(speed) / 1_000.))
        };
        let bus = fleet.profiles().iter().position(|p| p.length_mm() == 9_900);
        let mut w = install(&t, fleet.clone(), 1);
        let car = if let Some(bus) = bus {
            let r = register_path(&mut w, &t, &[2, 4, 6, 0, 9], Plan::Car).0;
            spawn(&mut w, r, bus as u32, front, speed);
            1 - bus as u32
        } else {
            0
        };
        let span = if inbound { 30_000 } else { 20_000 };
        let a = crossing(&mut w, &t, inbound, car, (29_000, 4_000, span, 5.));
        let h = a.vehicle;
        w.step_with_route_handoffs(TickInput::new(STEP), &[a])
            .unwrap();
        assert!(w.vehicle_route_handoffs(h).next().is_some());
        let mut crossed = false;
        let mut cold = None;
        let mut restored = 0;
        for tick in 1..=2_500 {
            // 慢车仍在获准的源侧保护以外。原先能跑完全程，但途中不能存档。
            let saved = later_queue::checked(&w);
            if speed == 600 && matches!(tick, 7 | 18 | 19 | 22 | 23) {
                assert!(w.vehicle_route_handoffs(h).next().is_some());
                let mut setup = input(&t, fleet.clone(), 3);
                setup.config = demand::queue_config();
                cold = Some(matrix::resume_input(
                    &saved,
                    revisions::handoff_input(setup),
                ));
                restored += 1;
            }
            let v = w.vehicle(h).unwrap();
            if v.status() == VehicleStatus::Completed {
                break;
            }
            w.step(TickInput::new(STEP)).unwrap();
            if let Some(other) = &mut cold {
                other.step(TickInput::new(STEP)).unwrap();
                matrix::equal(&w, other);
            }
            let next = w.vehicle(h).unwrap();
            if v.route_edge_index() == 0 && next.route_edge_index() == 1 {
                let advance = next.progress_mm().checked_sub(v.progress_mm()).unwrap();
                assert!((1..=500).contains(&advance));
                crossed = true;
            }
        }
        assert_eq!(restored, if speed == 600 { 5 } else { 0 });
        assert!(crossed);
        assert_eq!(w.vehicle(h).unwrap().status(), VehicleStatus::Completed);
        assert!(w.vehicle_route_handoffs(h).next().is_none());
    }
}

fn high_speed() -> Trial {
    let mut j = network();
    for i in [1, 4, 16, 17] {
        j.roads[i].speed_mm_s = 13_900;
    }
    compile(&j)
}

fn queued_fleet(decel: f64) -> (test_profiles::Profiles, u32) {
    let mut queue = test_profiles::car("queue", "motor");
    queue.iidm.desired_speed_meters_per_second = 0.001;
    let mut car = test_profiles::car("car", "motor");
    car.iidm.emergency_deceleration_meters_per_second_squared = decel;
    let fleet = test_profiles::compile(MODULE, &[car, queue]);
    let slow = fleet
        .profiles()
        .iter()
        .position(|p| p.desired_speed_mm_s() == 1)
        .unwrap() as u32;
    (fleet, slow)
}

fn standing_queue(
    w: &mut TrafficWorld,
    t: &Trial,
    inbound: bool,
    slow: u32,
    at: u32,
) -> [VehicleHandle; 2] {
    // 队首每秒至多前进 1 mm，后方 1.9 m 净距不足以让队尾起步。
    // 队尾按普通车的速度和制动参数生成，测试逐拍核对它确实静止。
    let r = queue_route(w, t, inbound);
    let head = spawn(w, r, slow, at + 6_400, 0);
    let tail = spawn(w, r, 1 - slow, at, 0);
    [head, tail]
}

fn queue_route(w: &mut TrafficWorld, t: &Trial, inbound: bool) -> RouteHandle {
    let paths: &[usize] = if inbound { &[2, 4, 6, 0, 9] } else { &[10] };
    register_path(w, t, paths, Plan::Car).0
}

#[test]
fn both_directions_reach_the_queue_with_room_to_stop() {
    let t = high_speed();
    let (fleet, slow) = queued_fleet(4.5);
    for inbound in [true, false] {
        for (span, first) in [(25_000, 63_000), (30_000, 69_000)] {
            for at in (first..=84_000).step_by(3_000) {
                let mut w = install(&t, fleet.clone(), 1);
                let [_, lead] = standing_queue(&mut w, &t, inbound, slow, at);
                let a = crossing(&mut w, &t, inbound, 1 - slow, (25_000, 13_900, span, 13.9));
                let h = a.vehicle;
                let mut handed = false;
                for tick in 1..=100 {
                    let before = w.vehicle(h).unwrap();
                    let rear = w.vehicle(lead).unwrap().progress_mm() - 4_500;
                    if tick == 1 {
                        w.step_with_route_handoffs(TickInput::new(STEP), &[a])
                            .unwrap();
                        assert!(w.vehicle_route_handoffs(h).next().is_some());
                    } else {
                        w.step(TickInput::new(STEP)).unwrap();
                    }
                    w.state.check_borrowed_gaps().unwrap();
                    let queued = w.vehicle(lead).unwrap();
                    assert_eq!(
                        (queued.progress_mm(), queued.carry_um(), queued.speed_mm_s()),
                        (at, 0, 0)
                    );
                    let v = w.vehicle(h).unwrap();
                    assert!(v.progress_mm() >= before.progress_mm());
                    assert!(v.route_edge_index() <= 1);
                    handed |= v.route_edge_index() == 1;
                    if inbound {
                        // 两车道原点相同。只用拍初队尾、拍末前杠和 v²/(2b)，
                        // 直接在走廊坐标验证，既不重用里程换算也不预支前车位移。
                        let left = u64::from(rear - v.progress_mm() - 2_001) * 1_000
                            - u64::from(v.carry_um());
                        assert!(
                            u64::from(v.speed_mm_s()).pow(2).div_ceil(9) <= left,
                            "span={span} at={at} tick={tick}"
                        );
                    }
                }
                assert!(handed && w.vehicle_route_handoffs(h).next().is_none());
                let v = w.vehicle(h).unwrap();
                let gap = w.vehicle(lead).unwrap().progress_mm() - 4_500 - v.progress_mm();
                assert!((2_000..=2_030).contains(&gap), "{gap}");
                assert!(v.speed_mm_s() <= 10);
            }
        }
    }
}

#[test]
fn unable_to_stop_behind_the_target_declines_the_request() {
    let t = high_speed();
    let (fleet, slow) = queued_fleet(3.);
    let mut w = install(&t, fleet, 1);
    // 扣除 2 m 最小间距和 1 mm 后余 31.499 m，紧急制动需要 32.202 m。
    standing_queue(&mut w, &t, true, slow, 63_000);
    let a = crossing(&mut w, &t, true, 1 - slow, (25_000, 13_900, 25_000, 13.9));
    w.step_with_route_handoffs(TickInput::new(STEP), &[a])
        .unwrap();
    assert!(w.vehicle_route_handoffs(a.vehicle).next().is_none());
    assert_eq!(w.vehicle(a.vehicle).unwrap().route_edge_index(), 0);
    w.step(TickInput::new(STEP)).unwrap();
}

#[test]
fn a_new_queue_after_the_grant_must_leave_braking_room() {
    let t = high_speed();
    let (fleet, slow) = queued_fleet(3.);
    for (tick, too_close, safe) in [(1, 63_000, 66_000), (4, 66_000, 69_000)] {
        let mut w = install(&t, fleet.clone(), 1);
        let r = queue_route(&mut w, &t, true);
        let a = crossing(&mut w, &t, true, 1 - slow, (25_000, 13_900, 25_000, 13.9));
        w.step_with_route_handoffs(TickInput::new(STEP), &[a])
            .unwrap();
        for _ in 1..tick {
            w.step(TickInput::new(STEP)).unwrap();
        }
        assert!(w.vehicle_route_handoffs(a.vehicle).next().is_some());
        assert_eq!(w.vehicle(a.vehicle).unwrap().route_edge_index(), 0);
        let queue = |at| {
            VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(slow), r, 0, at, 0)
                .with_open_entrance()
        };
        let digest = |w: &TrafficWorld| {
            w.direct_state_digest(crate::SnapshotDigestLimits::new(1 << 20))
                .unwrap()
        };
        let before = digest(&w);
        assert!(
            matches!(w.spawn_vehicle(queue(too_close)), Err(crate::SpawnError::UnsafeFollower { follower }) if follower == a.vehicle)
        );
        assert_eq!(digest(&w), before);
        let lead = w.spawn_vehicle(queue(safe)).unwrap();
        for _ in 0..100 {
            w.step(TickInput::new(STEP)).unwrap();
            w.capture_snapshot().unwrap();
        }
        let car = w.vehicle(a.vehicle).unwrap();
        assert_eq!(car.route_edge_index(), 1);
        assert!(w.vehicle_route_handoffs(a.vehicle).next().is_none());
        assert!(car.speed_mm_s() <= 10);
        assert!(w.vehicle(lead).unwrap().progress_mm() >= car.progress_mm() + 6_501);
    }
}

#[test]
fn queue_braking_survives_a_cold_start_before_and_after_front_handoff() {
    let t = high_speed();
    let (fleet, slow) = queued_fleet(4.5);
    let mut w = install(&t, fleet.clone(), 1);
    let [head, lead] = standing_queue(&mut w, &t, true, slow, 69_000);
    let a = crossing(&mut w, &t, true, 1 - slow, (25_000, 13_900, 25_000, 13.9));
    w.step_with_route_handoffs(TickInput::new(STEP), &[a])
        .unwrap();
    let mut restored = None;
    let mut stages = [false; 2];
    for _ in 0..100 {
        if let Some(h) = w.vehicle_route_handoffs(a.vehicle).next() {
            let i = usize::from(h.front_handed_off);
            if !stages[i] {
                let saved = w.capture_snapshot().unwrap();
                let mut setup = input(&t, fleet.clone(), 3);
                setup.config = demand::queue_config();
                restored = Some(matrix::resume_input(
                    &saved,
                    revisions::handoff_input(setup),
                ));
                stages[i] = true;
            }
        }
        w.step(TickInput::new(STEP)).unwrap();
        let cold = restored.as_mut().unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        matrix::equal(&w, cold);
    }
    assert_eq!(stages, [true, true]);
    w.despawn_vehicle(lead).unwrap();
    w.despawn_vehicle(head).unwrap();
    // 车头还要经过四个弯道和 B 的直行出口，沿用空路回环的完成预算。
    for _ in 0..2_500 {
        w.step(TickInput::new(STEP)).unwrap();
        if w.vehicle(a.vehicle).unwrap().status() == VehicleStatus::Completed {
            return;
        }
    }
    panic!("queue release did not drain: {:?}", w.vehicle(a.vehicle));
}
