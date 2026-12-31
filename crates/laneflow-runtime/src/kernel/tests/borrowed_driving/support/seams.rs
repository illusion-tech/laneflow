use super::*;
use std::f64::consts::FRAC_PI_2;

// 以读回的来源段号和弦端参数为分段。每段从各自的曲率律出发，
// 独立积分水平位移；编制器的姿态、曲率界和行程界均仅作比较。
const PARTS: usize = 32;
pub(super) struct Piece {
    pub(super) stations: [Station; PARTS + 1],
    step: f64,
    ratio: f64,
}

pub(super) fn rebuild_curve(j: &Junction, path: &turn::PathProof) -> Vec<Piece> {
    let Shape::Right {
        radius_mm,
        transition_mm,
        ..
    } = j.paths[0].shape
    else {
        unreachable!()
    };
    let r = f64::from(radius_mm) / 1_000.;
    let t = f64::from(transition_mm) / 1_000.;
    let mut end = Station {
        x: f64::from(j.roads[0].boundary_mm[0]) / 1000.,
        z: 0.,
        theta: 0.,
        k: 0.,
        dk: 0.,
    };
    let mut last = (1, 0.);
    let mut pieces = Vec::new();
    for c in &path.correspondence {
        let [a, b] = c.parameters;
        assert!(a < b);
        if last.0 != c.segment {
            assert_eq!((last.0 + 1, last.1, a), (c.segment, 1., 0.));
        } else {
            assert_eq!(a, last.1);
        }
        last = (c.segment, b);
        let (length, k, dk) = match c.segment {
            1 => (t, 0., 1. / (r * t)),
            2 => (FRAC_PI_2 * r - t, 1. / r, 0.),
            3 => (t, 1. / r, -1. / (r * t)),
            _ => unreachable!(),
        };
        let step = (b - a) * length / PARTS as f64;
        let mut s = Station {
            k: k + a * length * dk,
            dk,
            ..end
        };
        let stations = std::array::from_fn(|i| {
            let old = s;
            if i < PARTS {
                let at = |ds: f64| Station {
                    theta: old.theta + ds * (old.k + 0.5 * ds * dk),
                    ..old
                };
                let m = at(0.5 * step).tangent();
                let [u, v] = old.tangent();
                let [p, q] = at(step).tangent();
                s = Station {
                    x: old.x + step * (u + 4. * m[0] + p) / 6.,
                    z: old.z + step * (v + 4. * m[1] + q) / 6.,
                    k: old.k + step * dk,
                    ..at(step)
                };
            }
            old
        });
        end = stations[PARTS];
        let ratio = length * (b - a) * 1_000. / (c.progress_mm[1] - c.progress_mm[0]);
        pieces.push(Piece {
            stations,
            step,
            ratio,
        });
    }
    assert_eq!(last, (3, 1.));
    assert!((end.theta - FRAC_PI_2).abs() < 1e-11);
    let start_z = f64::from(j.roads[1].boundary_mm[1]) / 1_000. - end.z;
    for (piece, c) in pieces.iter_mut().zip(&path.correspondence) {
        for a in &mut piece.stations {
            a.z += start_z;
        }
        let mid = piece.stations[PARTS / 2];
        let [x, _, z] = c.bounds.midpoint;
        assert!(libm::hypot(mid.x - x, mid.z - z) < c.bounds.midpoint_error + 1e-8);
    }
    pieces
}

fn join(grade: Grade, body: Body, a: Station, b: Station) {
    let left = grade.motion(body, a);
    let right = grade.motion(body, b);
    assert!((left.pose.curvature - right.pose.curvature).abs() < 1e-12);
    assert!((left.rate - right.rate).abs() > 1e-4);
    for (p, q) in left.pose.wheels.iter().zip(right.pose.wheels) {
        assert!(p.iter().zip(q).all(|(x, y)| (x - y).abs() < 1e-10));
    }
    for side in [-0.5, 0.5] {
        let angle = |m: &Motion| {
            libm::atan2(
                body.wheelbase * m.pose.curvature,
                1. - side * body.track * m.pose.curvature,
            )
        };
        assert!((angle(&left) - angle(&right)).abs() < 1e-12);
    }
}

fn offset_grade(change: f64) -> Junction {
    let mut j = bus_junction();
    for r in &mut j.roads {
        r.boundary_mm[0] -= 42_600;
    }
    j.grade_rate = change;
    j
}

#[test]
fn all_four_joins_use_the_same_bounds_after_adding_the_long_wheelbase() {
    for change in [-0.0005, 0.0005] {
        let j = offset_grade(change);
        let t = compile(&j);
        let path = &t.paths()[0];
        let turn = path.steering.unwrap();
        let grade = Grade { slope: 0., change };
        let pieces = rebuild_curve(&j, path);
        let first = pieces.first().unwrap().stations[0];
        let end = pieces.last().unwrap().stations[PARTS];
        let mut joins = vec![(
            Station {
                k: 0.,
                dk: 0.,
                ..first
            },
            first,
        )];
        for pair in pieces.windows(2) {
            let a = pair[0].stations[PARTS];
            let b = pair[1].stations[0];
            if a.dk != b.dk {
                joins.push((a, b));
            }
        }
        joins.push((
            end,
            Station {
                k: 0.,
                dk: 0.,
                ..end
            },
        ));
        assert_eq!(joins.len(), 4);
        let mut distance = [0.; 3];
        let mut min_radius = [f64::INFINITY; 3];
        let mut max_rate = [0_f64; 3];
        for (i, body) in MODELS.into_iter().enumerate() {
            for &(a, b) in &joins {
                join(grade, body, a, b);
            }
            for (piece, c) in pieces.iter().zip(&path.correspondence) {
                let edge = path
                    .stations_mm
                    .partition_point(|&s| s as f64 <= c.progress_mm[0])
                    - 1;
                assert!(c.progress_mm[1] <= path.stations_mm[edge + 1] as f64);
                let mut prev: Option<Motion> = None;
                for &at in &piece.stations {
                    let m = grade.motion(body, at);
                    let k = m.pose.curvature;
                    let rate = m.rate.abs();
                    assert!(k.abs() * turn.minimum_rear_radius_m <= 1.);
                    assert!(rate <= turn.maximum_curvature_rate_per_m2);
                    assert!(m.travel * piece.ratio <= f64::from(path.ratio_ppm[edge]) / 1e6);
                    min_radius[i] = min_radius[i].min(1. / k.abs());
                    max_rate[i] = max_rate[i].max(rate);
                    for b in [-0.5 * body.track, 0.5 * body.track] {
                        let along = 1. - b * k;
                        let across = body.wheelbase * k;
                        assert!(along > 0. && libm::atan2(across, along).abs() <= 0.6);
                        let angular = body.wheelbase * rate * f64::from(turn.verified_speed_mm_s)
                            / 1000.
                            / (along * along + across * across);
                        assert!(angular <= 0.7);
                    }
                    if let Some(old) = prev {
                        let ds = piece.step * (old.travel + m.travel) / 2.;
                        distance[i] += ds;
                        let secant = (k - old.pose.curvature) / ds;
                        assert!((secant - (m.rate + old.rate) / 2.).abs() < 1e-9);
                    }
                    prev = Some(m);
                }
            }
        }
        let at = joins[1].0;
        let join_pose = MODELS.map(|b| grade.motion(b, at).pose);
        let mm = |i: usize| (1000. / join_pose[i].curvature.abs()).floor();
        assert_eq!([mm(0), mm(1), mm(2)], [23995., 23994., 23994.]);
        assert_eq!(
            min_radius.map(|r| (1000. * r).floor()),
            [23995., 23994., 23994.]
        );
        assert!((join_pose[1].rear_y - join_pose[2].rear_y).abs() > 1e-6);
        assert!((join_pose[1].curvature - join_pose[2].curvature).abs() < 1e-12);
        assert!((distance[1] - distance[2]).abs() > 1e-8);
        eprintln!(
            "坡率变化={change} 弦={} 四接缝 半径={min_radius:?} 变化率={max_rate:?} 行程={distance:?}",
            pieces.len()
        );
        for bus in [BUS, NARROW] {
            drive_after_adding_bus(&j, &t, bus);
        }
    }
}

fn drive_after_adding_bus(j: &Junction, t: &Trial, bus: Body) {
    let initial = TrafficWorld::install(input(t, profiles(), 1)).unwrap();
    let snapshot = initial.capture_snapshot().unwrap();
    let set = models([SMALL, bus], None);
    let next = input(t, set.clone(), 3);
    let mut w = crate::restore_lfrs(
        &crate::encode_lfrs(&snapshot),
        next.revision,
        next.profiles,
        next.source,
        next.config,
        next.execution,
        crate::SnapshotRestoreLimits::new(1 << 20, 1 << 12),
    )
    .unwrap()
    .into_world();
    let route = register(&mut w, t)[0];
    let long = set
        .profiles()
        .iter()
        .position(|p| p.geometry().wheelbase_mm == 6000)
        .unwrap() as u32;
    let cars = [
        spawn(&mut w, route, long, 34_000, 3_000),
        spawn(&mut w, route, 1 - long, 16_000, 3_000),
    ];
    let bodies = [bus, SMALL];
    let path = &t.paths()[0];
    let tracks = bodies.map(|b| sweep::Track::read(&w.revision(), path, b));
    let mut cold = matrix::resume_input(&w.capture_snapshot().unwrap(), input(t, set.clone(), 1));
    let read = |v: VehicleState| front(t, 0, v) * 1000 + i64::from(v.carry_um());
    let mut inside = [false; 2];
    for tick in 1..=1200 {
        let old = cars.map(|h| w.vehicle(h).unwrap());
        for world in [&mut w, &mut cold] {
            world.step(TickInput::new(STEP)).unwrap();
        }
        let snapshot = matrix::equal(&w, &cold);
        let mut reset = false;
        let rows = [0, 1].map(|i| {
            if old[i].status() != VehicleStatus::Active {
                return Vec::new();
            }
            let end = read(w.vehicle(cars[i]).unwrap());
            let start = read(old[i]);
            let axle = end as f64 / 1000. - 1000. * bodies[i].front;
            if !inside[i] && axle >= path.start_mm as f64 {
                assert!(axle < path.unwind_mm as f64);
                inside[i] = true;
                reset = true;
            }
            sweep::grade::graded(&tracks[i], bodies[i], start, end, j)
        });
        assert!(sweep::separated(&rows[0], &rows[1]), "换车后第 {tick} 拍");
        if reset {
            cold = matrix::resume_input(&snapshot, input(t, set.clone(), 1));
        }
        if cars
            .iter()
            .all(|&h| w.vehicle(h).unwrap().status() == VehicleStatus::Completed)
        {
            assert_eq!(inside, [true, true]);
            eprintln!("换车 h={} 长车轮距={} 完成={tick}", j.grade_rate, bus.track);
            assert!(w.state.conflict_read().committed_reservations().is_empty());
            assert!(w.state.conflict_read().duties().is_empty());
            return;
        }
    }
    panic!("换车后未排空");
}

#[test]
fn a_short_wheelbase_cannot_certify_the_joint_for_a_long_one() {
    // 两段路面的后轴高程和切向在接缝处相同。只有长轴距的前轮伸到抬升区。
    // 此分段路面超出单一二次面的编制域，独立核对不能用样车代表整族。
    let flat = |_: f64| 0.;
    let raised = |x: f64| {
        let d = (-x - 4.).max(0.);
        0.02 * d * d
    };
    for (body, continuous) in [(SMALL, true), (BUS, false)] {
        let on = |height: fn(f64) -> f64| {
            pose(
                body,
                Station {
                    x: 0.,
                    z: 0.,
                    theta: FRAC_PI_2,
                    k: 1. / 24.,
                    dk: 0.,
                },
                height,
            )
        };
        let a = on(flat);
        let b = on(raised);
        assert_eq!(a.rear_y, b.rear_y);
        assert_eq!((a.curvature - b.curvature).abs() < 1e-12, continuous);
        assert_eq!(dot(a.normal, b.normal) > 1. - 1e-12, continuous);
    }
}

fn tight(h: f64) -> Junction {
    let mut j = bus_junction();
    for r in &mut j.roads {
        r.boundary_mm[0] += 120_000;
    }
    j.grade_rate = h;
    j.design.default_vehicle.width_mm = 16_200;
    j.paths[0].vehicle = j.design.default_vehicle;
    j.paths[0].shape = Shape::Right {
        radius_mm: 8_001,
        transition_mm: 4_000,
        straightening_mm: 0,
        verified_mm_s: 8_000,
    };
    j
}

fn models(bodies: [Body; 2], limits: Option<(f64, f64)>) -> test_profiles::Profiles {
    let mut models = [
        test_profiles::car("car", "motor"),
        test_profiles::car("bus", "motor"),
    ];
    for (p, body) in models.iter_mut().zip(bodies) {
        p.iidm.length_meters = body.front + body.rear;
        let laneflow_compiler::RoadVehicleGeometryInput::RigidTwoAxle(ref mut g) = p.geometry
        else {
            unreachable!()
        };
        g.width_m = body.width;
        g.track_width_m = body.track;
        g.rear_overhang_m = body.rear;
        g.wheelbase_m = body.wheelbase;
        if let Some((angle, rate)) = limits {
            g.max_steering_angle_rad = angle;
            g.max_steering_rate_rad_s = rate;
        }
    }
    test_profiles::compile(MODULE, &models)
}
#[test]
fn only_the_wide_track_loses_forward_motion_at_the_graded_join() {
    for change in [0., 0.0005, -0.0005] {
        let j = tight(change);
        let t = compile(&j);
        let path = &t.paths()[0];
        let pieces = rebuild_curve(&j, path);
        let at = pieces
            .iter()
            .find(|p| p.stations[0].dk == 0.)
            .unwrap()
            .stations[0];
        // 极端尺寸只用于区分内轮前进条件。两车除轮距外几何和转向限值相同。
        let fleet = models(
            [15.9, 16.].map(|track| Body {
                width: 16.2,
                track,
                ..BUS
            }),
            Some((FRAC_PI_2 - 1e-4, 10.)),
        );
        let mut passed = 0;
        for (i, p) in fleet.profiles().iter().enumerate() {
            let track = f64::from(p.geometry().track_width_mm) / 1000.;
            let grade = Grade { slope: 0., change };
            let m = grade.motion(
                Body {
                    width: 16.2,
                    track,
                    ..BUS
                },
                at,
            );
            let inner = 1. + track * 0.5 * m.pose.curvature;
            let allowed = track == 15.9 || change == 0.;
            assert_eq!(inner > 0., allowed);
            let radius = path.steering.unwrap().minimum_rear_radius_m;
            assert_eq!(radius > track / 2., allowed);
            let mut w = TrafficWorld::install(input(&t, fleet.clone(), 1)).unwrap();
            let route = register(&mut w, &t)[0];
            let before = w.capture_snapshot().unwrap();
            let result = w.spawn_vehicle(
                VehicleSpawnInput::new(
                    VehicleProfileOrdinal::from_raw(i as u32),
                    route,
                    0,
                    34_000,
                    3_000,
                )
                .with_open_entrance(),
            );
            eprintln!(
                "接缝 h={change} 轮距={track} 内轮前向因子={inner} 半径下界={radius} 放入={}",
                result.is_ok()
            );
            if !allowed {
                let Err(crate::SpawnError::VehicleDesign(crate::VehicleDesignError::Steering {
                    violation,
                    ..
                })) = result
                else {
                    panic!("{result:?}")
                };
                assert_eq!(
                    violation.constraint,
                    laneflow_static_network::vehicle::SteeringConstraint::Forward
                );
                assert_eq!(violation.required(), 8_000.);
                assert!((violation.allowed() - radius * 1000.).abs() < 1e-9);
                assert_eq!(w.capture_snapshot().unwrap(), before);
                continue;
            }
            let h = result.unwrap();
            let mut cold =
                matrix::resume_input(&w.capture_snapshot().unwrap(), input(&t, fleet.clone(), 3));
            let mut crossed = false;
            for _ in 0..1200 {
                for world in [&mut w, &mut cold] {
                    world.step(TickInput::new(STEP)).unwrap();
                }
                matrix::equal(&w, &cold);
                crossed |= w.conflict_reservation(h).is_some();
                if w.vehicle(h).unwrap().status() == VehicleStatus::Completed {
                    break;
                }
            }
            assert!(crossed);
            assert_eq!(w.vehicle(h).unwrap().status(), VehicleStatus::Completed);
            assert!(w.state.conflict_read().committed_reservations().is_empty());
            assert!(w.state.conflict_read().duties().is_empty());
            passed += 1;
        }
        assert_eq!(passed, if change == 0. { 2 } else { 1 });
    }
}
