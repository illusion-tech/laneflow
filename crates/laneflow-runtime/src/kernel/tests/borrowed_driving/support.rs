//! 以四点求高和前向根独立检查二次坡面。数值对照只用来检出反例，连续界仍由编制器证明。
use super::*;
use sweep::{BUS, Body, SMALL};

type Vector = [f64; 3];
fn dot(a: Vector, b: Vector) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
fn cross([x, y, z]: Vector, [u, v, w]: Vector) -> Vector {
    [y * w - z * v, z * u - x * w, x * v - y * u]
}
fn unit(d: Vector) -> Vector {
    let len = libm::sqrt(dot(d, d));
    assert!(len > 1e-10);
    d.map(|x| x / len)
}

struct Pose {
    forward: Vector,
    normal: Vector,
    rear_y: f64,
    curvature: f64,
}

fn pose(body: Body, x: f64, theta: f64, k: f64, height: impl Fn(f64) -> f64) -> Pose {
    let (u, v) = (-libm::sin(theta), libm::cos(theta));
    let b = body.track * 0.5;
    let axle = |d: f64| {
        let center = x + d * u;
        let a = height(center + b * v);
        let c = height(center - b * v);
        ((a + c) * 0.5, a - c)
    };
    let (rear_y, roll) = axle(0.);
    let (mut lo, mut hi) = (0., body.wheelbase);
    for _ in 0..60 {
        let d = (lo + hi) / 2.;
        if libm::hypot(d, axle(d).0 - rear_y) < body.wheelbase {
            lo = d;
        } else {
            hi = d;
        }
    }
    let (front_y, other) = axle(hi);
    assert!((libm::hypot(hi, front_y - rear_y) - body.wheelbase).abs() < 1e-12);
    let forward = unit([hi * u, front_y - rear_y, hi * v]);
    let normal = unit(cross(
        forward,
        [v * body.track, (roll + other) / 2., -u * body.track],
    ));
    let left = cross(normal, forward);
    assert!(normal[1] > 0.);
    let lift = |a: f64, c: f64| [a, -(a * normal[0] + c * normal[2]) / normal[1], c];
    let tangent = lift(u, v);
    let bend = lift(-v * k, u * k);
    let norm = libm::sqrt(dot(tangent, tangent));
    let curvature = dot(normal, cross(tangent, bend)).abs() / (norm * norm * norm);
    for (distance, front) in [(0., false), (body.wheelbase, true)] {
        for lateral in [-b, b] {
            let wheel: Vector = std::array::from_fn(|n| distance * forward[n] + lateral * left[n]);
            let y = height(x + wheel[0]);
            assert!(y.is_finite());
            assert!(dot(wheel, forward) <= body.front + 1e-12 && dot(wheel, forward) >= -body.rear);
            assert!(dot(wheel, left).abs() <= body.width / 2. + 1e-12);
            let along = 1. - lateral * curvature;
            assert!(along > 0.);
            if front {
                assert!(libm::atan2(distance * curvature, along) <= 0.6);
            }
        }
    }
    Pose {
        forward,
        normal,
        rear_y,
        curvature,
    }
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
        let on =
            |height: fn(f64) -> f64| pose(body, 0., std::f64::consts::FRAC_PI_2, 1. / 24., height);
        let a = on(flat);
        let b = on(raised);
        assert_eq!(a.rear_y, b.rear_y);
        assert_eq!((a.curvature - b.curvature).abs() < 1e-12, continuous);
        assert_eq!(dot(a.normal, b.normal) > 1. - 1e-12, continuous);
    }
    let mut j = bus_junction();
    j.grade_rate = 0.01;
    let limits = CompileProfile::single_network_1m_stable_entities();
    assert!(matches!(
        turn::verify(&[j], &limits, u64::MAX),
        Err(turn::Failure::Missing("支承面投影或前向根"))
    ));
}

#[test]
fn two_wheelbases_and_a_track_change_on_the_same_plane_and_curved_grade() {
    let narrow = Body { track: 1.6, ..BUS };
    for body in [SMALL, BUS, narrow] {
        for theta in [0., 0.61, std::f64::consts::FRAC_PI_2] {
            let p = pose(body, 12., theta, 1. / 24., |x| 0.05 * x);
            let normal = unit([-0.05, 1., 0.]);
            assert!((dot(p.normal, normal) - 1.).abs() < 1e-12);
            assert!(dot(p.forward, normal).abs() < 1e-12);
        }
    }
    for h in [0.0005, -0.0005] {
        let mut j = bus_junction();
        j.grade_rate = h;
        let trial = compile(&j);
        let path = &trial.paths()[0];
        let turn = path.steering.unwrap();
        let height = |x: f64| 0.5 * h * x * x;
        let mut saw_millimetre = false;
        let mut previous: Option<[Pose; 3]> = None;
        let mut distance = [0.; 3];
        // 从北向西的两段回旋线夹圆弧。使用水平米积分，不使用工具的转向界生成姿态。
        let radius = 24.;
        let ramp = 10.;
        let length = radius * std::f64::consts::FRAC_PI_2 + ramp;
        let theta = |s: f64| {
            if s < ramp {
                s * s / (2. * radius * ramp)
            } else if s > length - ramp {
                std::f64::consts::FRAC_PI_2 - (length - s) * (length - s) / (2. * radius * ramp)
            } else {
                (s - ramp * 0.5) / radius
            }
        };
        let step = length / 4096.;
        let mut x = 0.;
        for i in 0..=4096 {
            let s = f64::from(i) * step;
            if i > 0 {
                x -= step * libm::sin(theta(s - 0.5 * step));
            }
            let k = s.min(length - s).min(ramp) / (ramp * radius);
            let poses = [SMALL, BUS, narrow].map(|body| pose(body, x, theta(s), k, height));
            for (n, p) in poses.iter().enumerate() {
                assert!(p.curvature * turn.minimum_rear_radius_m <= 1.);
                if let Some(ref old) = previous {
                    let ds = libm::hypot(step, p.rear_y - old[n].rear_y);
                    distance[n] += ds;
                    let rate = (p.curvature - old[n].curvature).abs() / ds;
                    assert!(rate <= turn.maximum_curvature_rate_per_m2);
                }
            }
            if k > 0. {
                let mm = |n: usize| (1_000. / poses[n].curvature).floor();
                saw_millimetre |= (mm(0) - mm(1)).abs() == 1.;
            }
            // 二次路面轮距项在轴间抵消，在轴高和轮迹中仍存在。
            assert!((poses[1].curvature - poses[2].curvature).abs() < 1e-12);
            if i == 0 {
                assert!((poses[1].rear_y - poses[2].rear_y).abs() > 1e-6);
            }
            previous = Some(poses);
        }
        assert!(saw_millimetre);
        let ratio = f64::from(*path.ratio_ppm.iter().max().unwrap()) / 1e6;
        assert!(distance.iter().all(|&d| d >= length && d <= length * ratio));
        // 先仅绑定短轴距，仍用同一份几何和统一界恢复含长轴距的配置集。
        let initial = TrafficWorld::install(input(&trial, profiles(), 1)).unwrap();
        let snapshot = initial.capture_snapshot().unwrap();
        let next = input(&trial, fleet(), 3);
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
        let route = register(&mut w, &trial)[0];
        let cars = [0, 1].map(|i| spawn(&mut w, route, i, 34_000 - 18_000 * i, 3_000));
        for _ in 0..1200 {
            w.step(TickInput::new(STEP)).unwrap();
            if cars
                .iter()
                .all(|&h| w.vehicle(h).unwrap().status() == VehicleStatus::Completed)
            {
                break;
            }
        }
        assert!(
            cars.iter()
                .all(|&h| w.vehicle(h).unwrap().status() == VehicleStatus::Completed)
        );
    }
}
