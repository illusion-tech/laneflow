//! 只从四个取样高度求姿态。用隐函数求导，沿实际后轴行程求曲率变化率。
//! 点值对照用于找错，不代替编制器对全域的连续证明。
use super::*;
use sweep::{BUS, Body, SMALL};

#[path = "support/seams.rs"]
mod seams;

#[path = "support/plateau.rs"]
mod plateau;

type Vector = [f64; 3];
fn dot(a: Vector, b: Vector) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
pub(super) fn cross([x, y, z]: Vector, [u, v, w]: Vector) -> Vector {
    [y * w - z * v, z * u - x * w, x * v - y * u]
}
fn unit(d: Vector) -> Vector {
    let len = libm::sqrt(dot(d, d));
    assert!(len > 1e-10);
    d.map(|x| x / len)
}

fn add(a: Vector, b: Vector) -> Vector {
    std::array::from_fn(|i| a[i] + b[i])
}

pub(super) struct Pose {
    pub(super) forward: Vector,
    pub(super) normal: Vector,
    pub(super) rear_y: f64,
    pub(super) curvature: f64,
    pub(super) wheels: [Vector; 4],
}

#[derive(Clone, Copy)]
struct Station {
    x: f64,
    z: f64,
    // 从北向西为正，实际带符号的支承面曲率由上向与叉积决定。
    theta: f64,
    k: f64,
    dk: f64,
}

impl Station {
    fn tangent(self) -> [f64; 2] {
        [-libm::sin(self.theta), libm::cos(self.theta)]
    }
}

fn pose(body: Body, at: Station, height: impl Fn(f64) -> f64) -> Pose {
    pose_on(body, [at.x, at.z], at.tangent(), at.k, |x, _| height(x))
}

// 正交直路直接用来源的精确方向，避免把 cos(π/2) 的舍入残差当作横向分量。
fn pose_on(
    body: Body,
    [x, z]: [f64; 2],
    [u, v]: [f64; 2],
    k: f64,
    height: impl Fn(f64, f64) -> f64,
) -> Pose {
    let b = body.track * 0.5;
    let axle = |d: f64| {
        let center = x + d * u;
        let z = z + d * v;
        let a = height(center + b * v, z - b * u);
        let c = height(center - b * v, z + b * u);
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
    let curvature = dot(normal, cross(tangent, bend)) / (norm * norm * norm);
    let wheels = std::array::from_fn(|i| {
        let l = if i < 2 { 0. } else { body.wheelbase };
        let j = if i % 2 == 0 { b } else { -b };
        let w: Vector = std::array::from_fn(|n| l * forward[n] + j * left[n]);
        assert!((dot(w, forward) - l).abs() < 1e-12 && (dot(w, left) - j).abs() < 1e-12);
        assert!(l <= body.front && j.abs() <= body.width * 0.5);
        [x + w[0], height(x + w[0], z + w[2]), z + w[2]]
    });
    Pose {
        forward,
        normal,
        rear_y,
        curvature,
        wheels,
    }
}

pub(super) struct Motion {
    pub(super) pose: Pose,
    pub(super) travel: f64,
    pub(super) rate: f64,
}

#[derive(Clone, Copy)]
struct Grade {
    slope: f64,
    change: f64,
}

impl Grade {
    fn height(self, x: f64) -> f64 {
        x * (self.slope + 0.5 * self.change * x)
    }

    fn motion(self, body: Body, at: Station) -> Motion {
        Motion::on(body, [at.x, at.z], at.tangent(), [at.k, at.dk], |x| {
            [self.height(x), self.slope + self.change * x]
        })
    }
}

impl Motion {
    // 输入水平弧长下的曲率和变化率。输出按后轴两轮平均高程求出的空间行程换算。
    pub(super) fn on(
        body: Body,
        origin: [f64; 2],
        [u, v]: [f64; 2],
        [k, dk]: [f64; 2],
        surface: impl Fn(f64) -> [f64; 2],
    ) -> Self {
        let pose = pose_on(body, origin, [u, v], k, |x, _| surface(x)[0]);
        let (du, dv) = (-k * v, k * u);
        let t = pose.forward;
        let n = pose.normal;
        let ell = body.wheelbase;
        let d = ell * (t[0] * u + t[2] * v);
        let rise = ell * t[1];
        // 每轮分别求高、沿水平弧长的偏导和沿轴间水平距离的偏导。
        let sample = |offset: f64, side: f64| {
            let x = origin[0] + offset * u + side * v;
            let [height, slope] = surface(x);
            (height, slope * (u + offset * du + side * dv), slope * u)
        };
        let pair = |offset| {
            let a = sample(offset, body.track / 2.);
            let b = sample(offset, -body.track / 2.);
            (
                (a.1 + b.1) / 2.,
                (a.2 + b.2) / 2.,
                a.0 - b.0,
                a.1 - b.1,
                a.2 - b.2,
            )
        };
        let (rear, _, roll, droll, _) = pair(0.);
        let (front, partial, other, dother, offset_derivative) = pair(d);
        let denominator = d + rise * partial;
        assert!(denominator > 0.);
        let dd = -rise * (front - rear) / denominator;
        let dt = [
            dd * u + d * du,
            front + partial * dd - rear,
            dd * v + d * dv,
        ]
        .map(|x| x / ell);
        let lateral = [body.track * v, (roll + other) / 2., -body.track * u];
        let dl = [
            body.track * dv,
            (droll + dother + offset_derivative * dd) / 2.,
            -body.track * du,
        ];
        let axis = cross(t, lateral);
        let dn_raw = add(cross(dt, lateral), cross(t, dl));
        let dn: Vector = std::array::from_fn(|i| {
            (dn_raw[i] - n[i] * dot(n, dn_raw)) / libm::sqrt(dot(axis, axis))
        });
        // 在当前支承平面提升导数，再对每个提升结果求全导数。
        let lift = |x: f64, z: f64| [x, -(n[0] * x + n[2] * z) / n[1], z];
        let velocity = lift(u, v);
        let acceleration = lift(du, dv);
        let jerk = lift(-dk * v - k * dv, dk * u + k * du);
        let derivative = |a: Vector, mut b: Vector| {
            b[1] -= dot(dn, a) / n[1];
            b
        };
        let dv = derivative(velocity, acceleration);
        let da = derivative(acceleration, jerk);
        let num = dot(dn, cross(velocity, acceleration))
            + dot(n, add(cross(dv, acceleration), cross(velocity, da)));
        let v2 = dot(velocity, velocity);
        let travel = libm::hypot(1., rear);
        let rate = (num / libm::sqrt(v2) - 3. * pose.curvature * dot(velocity, dv)) / (v2 * travel);
        Motion { pose, travel, rate }
    }
}

const NARROW: Body = Body { track: 1.6, ..BUS };
const MODELS: [Body; 3] = [SMALL, BUS, NARROW];

#[test]
fn an_inclined_plane_and_a_changing_grade_use_actual_rear_travel() {
    for body in MODELS {
        for theta in [0., 0.61, std::f64::consts::FRAC_PI_2] {
            let a = Station {
                x: 12.,
                z: 0.,
                theta,
                k: 1. / 24.,
                dk: -1. / 240.,
            };
            let [u, v] = a.tangent();
            let slope = 0.05;
            let m = Grade { slope, change: 0. }.motion(body, a);
            let normal = unit([-slope, 1., 0.]);
            assert!((dot(m.pose.normal, normal) - 1.).abs() < 1e-12);
            assert!(dot(m.pose.forward, normal).abs() < 1e-12);
            let scale = libm::hypot(1., slope);
            let travel = libm::hypot(1., slope * u);
            let squared = travel * travel;
            let lifted = -a.k * scale / (travel * squared);
            let rate = -(a.dk + 3. * a.k * a.k * slope * slope * u * v / squared) * scale
                / (squared * squared);
            assert!((m.travel - travel).abs() < 1e-12);
            assert!((m.pose.curvature - lifted).abs() < 1e-12);
            assert!((m.rate - rate).abs() < 1e-12);
            for (i, [x, y, z]) in m.pose.wheels.into_iter().enumerate() {
                assert!((y - slope * x).abs() < 1e-12);
                let radial = libm::hypot(libm::hypot(x - a.x, z), y - m.pose.rear_y);
                let expected =
                    libm::hypot(if i < 2 { 0. } else { body.wheelbase }, body.track / 2.);
                assert!((radial - expected).abs() < 1e-12);
            }
        }
        // 以 x 为纵向。顺行、斜行和反向均为水平直线，俯仰本身不要求转向。
        for change in [-0.001, 0.001] {
            let grade = Grade { slope: 0., change };
            for sign in [-1., 1.] {
                for angle in [0., libm::asin(0.2)] {
                    for i in -40..=40 {
                        let x = f64::from(i) / 10.;
                        let a = Station {
                            x,
                            z: x * libm::tan(angle),
                            theta: angle - sign * std::f64::consts::FRAC_PI_2,
                            k: 0.,
                            dk: 0.,
                        };
                        let [u, _] = a.tangent();
                        let m = grade.motion(body, a);
                        assert_eq!((m.pose.curvature, m.rate), (0., 0.));
                        assert!((m.travel - libm::hypot(1., change * x * u)).abs() < 1e-12);
                        let [rear_l, rear_r, front_l, front_r] = m.pose.wheels;
                        for p in m.pose.wheels {
                            assert!(p[2].abs() < 4. && p[1] == grade.height(p[0]));
                        }
                        let twist = (front_l[1] - front_r[1]) - (rear_l[1] - rear_r[1]);
                        if angle != 0. {
                            assert!(twist.abs() > 0.0008);
                        }
                    }
                }
            }
        }
    }
}
