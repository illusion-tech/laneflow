//! 验证限速决定转向条件。改变车身之外的一项参数，初速降到零不能补足转向能力。
use super::*;
use laneflow_static_network::vehicle::SteeringConstraint;

fn check(
    t: &Trial,
    car: laneflow_compiler::VehicleProfileInput<'_>,
    speed: u32,
    reject: Option<SteeringConstraint>,
) {
    let fleet = test_profiles::compile(MODULE, &[car]);
    let profile = &fleet.profiles()[0];
    let mut w = TrafficWorld::install(input(t, fleet.clone(), 1)).unwrap();
    let route = register(&mut w, t)[0];
    let path = &t.paths()[0];
    let steering = path.steering.unwrap();
    let start = |speed| {
        VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 33_000, speed)
            .with_open_entrance()
    };
    if let Some(reason) = reject {
        let before = w.capture_snapshot().unwrap();
        let cursor = w.event_cursor();
        for initial in [0, speed] {
            let result = w.spawn_vehicle(start(initial));
            let Err(crate::SpawnError::VehicleDesign(crate::VehicleDesignError::Steering {
                violation,
                ..
            })) = result
            else {
                panic!("{result:?}")
            };
            assert_eq!(violation.constraint, reason);
            assert!(violation.required() > violation.allowed());
            assert_eq!(before, w.capture_snapshot().unwrap());
            assert_eq!(cursor, w.event_cursor());
            if reason == SteeringConstraint::Rate && steering.verified_speed_mm_s == 8_000 {
                // 直线和最急弯处都小于允许值，在内部曲率 1/37 处反超。
                let base = 6. * 8. / 80.;
                assert!(base < violation.allowed() && base / 1.17 < violation.allowed());
                assert!((violation.required() - base * 37. / 36.).abs() < 1e-12);
            }
            eprintln!(
                "转向拒绝 初速 {initial} 验证 {} mm/s {violation}",
                steering.verified_speed_mm_s
            );
        }
        return;
    }
    let h = w.spawn_vehicle(start(speed)).unwrap();
    let mut cold = matrix::resume_with(t, &w.capture_snapshot().unwrap(), fleet.clone());
    let mut crossed = false;
    let mut peak = 0;
    let mut old = -3_000_i64 * 1_000;
    for tick in 1..=700 {
        w.step(TickInput::new(STEP)).unwrap();
        cold.step(TickInput::new(STEP)).unwrap();
        let saved = matrix::equal(&w, &cold);
        let v = w.vehicle(h).unwrap();
        let held = w.conflict_reservation(h).is_some();
        assert_eq!(
            held,
            expects_reservation(path, v, 0, i64::from(profile.length_mm()))
        );
        if held && !crossed {
            cold = matrix::resume_with(t, &saved, fleet.clone());
        }
        crossed |= held;
        let now = front(t, 0, v) * 1_000 + i64::from(v.carry_um());
        assert!(v.speed_mm_s() <= speed);
        assert!((0..=i64::from(speed) * STEP as i64).contains(&(now - old)));
        if held {
            peak = peak.max(v.speed_mm_s());
        }
        old = now;
        if v.status() == VehicleStatus::Completed {
            assert!(crossed);
            assert_eq!(peak, speed);
            assert!(w.state.conflict_read().committed_reservations().is_empty());
            assert!(w.state.conflict_read().duties().is_empty());
            eprintln!(
                "转向通过 验证 {} mm/s 实速 {peak} mm/s 完成 {tick} 拍",
                steering.verified_speed_mm_s
            );
            return;
        }
    }
    panic!("steering route did not finish");
}

#[test]
fn inner_wheel_and_interior_rate_limit_are_checked_at_the_replayed_speed() {
    let mut j = bus_junction();
    j.paths[0].shape = Shape::Right {
        radius_mm: 10_000,
        transition_mm: 8_000,
        straightening_mm: 0,
        verified_mm_s: 8_000,
    };
    let t = compile(&j);
    for (angle, rate, reject) in [
        (0.6, 0.65, None),
        (0.5, 0.65, Some(SteeringConstraint::Angle)),
        (0.6, 0.61, Some(SteeringConstraint::Rate)),
    ] {
        let mut bus = test_profiles::car("turn", "motor");
        bus.iidm.length_meters = 9.9;
        let laneflow_compiler::RoadVehicleGeometryInput::RigidTwoAxle(ref mut shape) = bus.geometry
        else {
            unreachable!()
        };
        shape.width_m = 2.55;
        shape.wheelbase_m = 6.;
        shape.track_width_m = 2.;
        shape.rear_overhang_m = 0.4;
        shape.max_steering_angle_rad = angle;
        shape.max_steering_rate_rad_s = rate;
        check(&t, bus, 5_000, reject);
    }
}

#[test]
fn thirty_two_metre_transition_distinguishes_nineteen_from_twenty() {
    let mut j = junction();
    j.pavement = Rectangle {
        min: [-200_000; 2],
        max: [200_000; 2],
    };
    for road in &mut j.roads {
        road.boundary_mm = road.boundary_mm.map(|x| 5 * x);
        road.speed_mm_s = 18_000;
    }
    j.paths[0].speed_mm_s = 18_000;
    for (verified_mm_s, reject) in [(19_000, None), (20_000, Some(SteeringConstraint::Rate))] {
        j.paths[0].shape = Shape::Right {
            radius_mm: 80_000,
            transition_mm: 32_000,
            straightening_mm: 0,
            verified_mm_s,
        };
        let t = compile(&j);
        let law = t.paths()[0].steering.unwrap();
        assert_eq!(law.verified_speed_mm_s, verified_mm_s);
        assert!((law.maximum_curvature_rate_per_m2 - 1. / 2_560.).abs() < 1e-16);
        let mut car = test_profiles::car("turn", "motor");
        car.iidm.desired_speed_meters_per_second = 23.;
        let laneflow_compiler::RoadVehicleGeometryInput::RigidTwoAxle(ref mut shape) = car.geometry
        else {
            unreachable!()
        };
        shape.max_steering_rate_rad_s = 0.020;
        check(&t, car, 18_000, reject);
    }
}
