//! 独立核对直线走廊上的五次横移。坐标沿向西站位 s、向北横距 z，单位米。
//! 从编制来源与车辆参数核实本算例的尺寸后方可使用。
use super::*;

pub(super) const SEAM: f64 = 1.75;
pub(super) const ORIGIN: f64 = -55.;
pub(super) type Point = [f64; 2];
pub(super) type Bounds = [[f64; 2]; 2];

// 两侧站位误差各保留 1 毫米。两车道同层且在 z=1.75 米处无缝相接。
impl Plan {
    pub(super) fn length(self) -> f64 {
        self.length_mm() as f64 / 1000.
    }
    pub(super) fn inside(self, [[a, b], [l, r]]: Bounds) -> bool {
        let [lo, hi] = self.window().map(|mm| mm as f64 / 1000.);
        a > lo + 0.001 && b < hi - 0.001 && l > -1.75 && r < 5.25
    }
}

// p = -dz/ds。按实际横移长度换算到水平站位，两端之外沿各自中心线直行。
impl Shift {
    fn slope(self, t: f64) -> f64 {
        let v = t * (1. - t);
        105. / self.plan.length() * v * v
    }
    fn slope_rate(self, t: f64) -> f64 {
        let len = self.plan.length();
        210. * t * (1. - t) * (1. - 2. * t) / (len * len)
    }
    fn speed(self, t: f64) -> f64 {
        libm::sqrt(1. + self.slope(t) * self.slope(t))
    }
}

#[derive(Clone, Copy)]
pub(super) struct Pose {
    pub rear: Point,
    pub cos: f64,
    pub sin: f64,
}

pub(super) struct Rigid {
    vehicle: Body,
    pub rear: Point,
    pub pose: support::Pose,
    pub left: [f64; 3],
    pub rate: f64,
    pub travel: f64,
}

impl Rigid {
    pub fn point(&self, a: f64, b: f64, h: f64) -> Point {
        let delta =
            |i: usize| a * self.pose.forward[i] + b * self.left[i] + h * self.pose.normal[i];
        [self.rear[0] - delta(0), self.rear[1] + delta(2)]
    }

    // 车身与公共边界的交点也须在已提交的侧向占用内。沿十二条棱线性裁切，
    // 因而每一侧的所有站位极值只可能在角点或下列交点上。
    pub fn clipped(&self) -> [Option<Point>; 2] {
        let half = self.vehicle.width / 2.;
        let corners = std::array::from_fn::<_, 8, _>(|i| {
            self.point(
                [-self.vehicle.rear, self.vehicle.front][i & 1],
                [-half, half][i >> 1 & 1],
                [-0.15, 1.15][i >> 2],
            )
        });
        [1., -1.].map(|side| {
            let mut lo = f64::INFINITY;
            let mut hi = f64::NEG_INFINITY;
            for i in 0..8 {
                let [a, z] = corners[i];
                if (z - SEAM) * side >= 0. {
                    lo = lo.min(a);
                    hi = hi.max(a);
                }
                for bit in [1, 2, 4] {
                    if i & bit != 0 {
                        continue;
                    }
                    let [b, w] = corners[i | bit];
                    if (z - SEAM) * (w - SEAM) < 0. {
                        let s = a + (b - a) * ((SEAM - z) / (w - z));
                        lo = lo.min(s);
                        hi = hi.max(s);
                    }
                }
            }
            (lo <= hi).then_some([lo, hi])
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct Shift {
    pub start: f64,
    pub surface: Profile,
    pub plan: Plan,
}

impl Shift {
    pub fn rigid(self, offset: f64) -> Rigid {
        self.rigid_for(self.plan.body(), offset)
    }

    pub fn rigid_for(self, vehicle: Body, offset: f64) -> Rigid {
        let Pose {
            rear: [s, z],
            cos,
            sin,
        } = self.at(offset);
        // 航向角为 π+atan(p)，先把沿走廊的导数换算为沿水平弧长的导数。
        let t = offset / self.plan.length();
        assert!((0.0..=1.0).contains(&t));
        let p = self.slope(t);
        let dp = self.slope_rate(t);
        let ddp = 210. * (1. - 6. * t * (1. - t))
            / (self.plan.length() * self.plan.length() * self.plan.length());
        let cos2 = cos * cos;
        let k = dp * cos * cos2;
        let dk = cos2 * cos2 * (ddp - 3. * p * dp * dp * cos2);
        let support::Motion { pose, travel, rate } =
            support::Motion::on(vehicle, [ORIGIN - s, z], [-cos, -sin], [k, dk], |x| {
                let [h, d, _] = self.surface.jet(ORIGIN - x);
                [h, -d]
            });
        let left = support::cross(pose.normal, pose.forward);
        Rigid {
            vehicle,
            rear: [s, z],
            pose,
            left,
            rate,
            travel: travel / cos,
        }
    }

    // 用相邻站位的姿态差与独立行程积分交叉检查隐式微分。这里只查拍内点值，
    // 完整闭区间上的转向限制仍由原来的受预算查询证明。
    pub fn verify_rate(self, vehicle: Body, offset: f64, body: &Rigid) {
        let delta = 0.0005;
        let (lo, hi) = (offset - delta, offset + delta);
        assert!(lo >= 0. && hi <= self.plan.length());
        let travel = self.distance_for(vehicle, hi) - self.distance_for(vehicle, lo);
        let dk =
            self.rigid_for(vehicle, hi).pose.curvature - self.rigid_for(vehicle, lo).pose.curvature;
        assert!((travel / (2. * delta) - body.travel).abs() < 1e-7);
        assert!((dk / travel - body.rate).abs() < 1e-9);
    }

    pub fn at(self, offset: f64) -> Pose {
        let t = (offset / self.plan.length()).clamp(0., 1.);
        let v = 1. - t;
        // 直接用剩余权重，避免终点附近两个相近值相减。
        let z = 3.5 * v * v * v * (1. + 3. * t + 6. * t * t);
        let cos = 1. / self.speed(t);
        Pose {
            rear: [self.start + offset, z],
            cos,
            sin: self.slope(t) * cos,
        }
    }

    pub fn span(self, lo: f64, hi: f64) -> Span {
        assert!(lo.is_finite() && hi.is_finite() && lo <= hi);
        let a = self.at(lo);
        let b = self.at(hi);
        let mid = self.at((self.plan.length() / 2.).clamp(lo, hi));
        // z 单调，sin 在半程达到最大，cos 在此达到最小。
        Span {
            plan: self.plan,
            graded: self.surface.rise() != 0.,
            s: [a.rear[0], b.rear[0]],
            z: [b.rear[1], a.rear[1]],
            cos: [mid.cos, a.cos.max(b.cos)],
            sin: [a.sin.min(b.sin), mid.sin],
        }
    }
}

pub(super) struct Span {
    plan: Plan,
    graded: bool,
    s: Point,
    z: Point,
    cos: Point,
    sin: Point,
}

impl Span {
    // 以整个车体上的常量区间 a、b 对上述位姿界作线性组合。方向系数非负。
    fn cover(&self, [a, b]: Point, [l, r]: Point, margin: f64) -> Bounds {
        let product = |[l, r]: Point, [x, y]: Point| [(l * x).min(l * y), (r * x).max(r * y)];
        // 1 微米保护数值运算与独立行程反解的舍入。
        let pad = 1e-6 + if self.graded { margin } else { 0. };
        let sum = |[s, t]: Point, [u, v]: Point, [x, y]: Point| [s + u + x - pad, t + v + y + pad];
        [
            sum(self.s, product([a, b], self.cos), product([l, r], self.sin)),
            sum(
                self.z,
                product([-b, -a], self.sin),
                product([l, r], self.cos),
            ),
        ]
    }

    pub fn body(&self) -> Bounds {
        self.body_for(self.plan.body())
    }

    pub fn body_for(&self, vehicle: Body) -> Bounds {
        self.cover(
            [-vehicle.rear, vehicle.front],
            [-vehicle.width / 2., vehicle.width / 2.],
            BODY_PAD,
        )
    }

    pub fn wheels(&self) -> [Bounds; 4] {
        self.wheels_for(self.plan.body())
    }

    pub fn wheels_for(&self, vehicle: Body) -> [Bounds; 4] {
        let half = vehicle.track / 2.;
        std::array::from_fn(|i| {
            let a = [0., vehicle.wheelbase][i / 2];
            let b = [half, -half][i % 2];
            // g=0.0021。轴距与左右向正交化产生的水平偏差至多
            // (6/2 + 1*2)*g² 米，覆盖辅助取高点与正交化后的轮心投影。
            self.cover([a; 2], [b; 2], 0.00004)
        })
    }

    pub fn swept(&self) -> Swept {
        // 同时检查首拍取整段与清尾拍的余程，两者均可伸出横移参数域。
        assert!(self.wheels().into_iter().all(|w| self.plan.inside(w)));
        let body = self.body();
        assert!(self.plan.inside(body));
        let [[a, b], [lo, hi]] = body;
        Swept::bounds([ORIGIN - b, lo], [ORIGIN - a, hi])
    }
}

// 只在逐拍对照求真值，不用于取代静态闭区间检查。p 的前四阶导数绝对值
// 分别不超过 1.75、7、42、84，故 speed 关于 t 的四阶导数小于 1000。
// 256 等分的复合辛普森余项 <= 45*1000/(180*256^4) 米，低于 0.059 微米。
impl Shift {
    fn planar(self, s: f64) -> f64 {
        let h = s / (self.plan.length() * 256.);
        let mut total = 1. + self.speed(s / self.plan.length());
        for i in 1..256 {
            total += (if i % 2 == 0 { 2. } else { 4. }) * self.speed(h * f64::from(i));
        }
        total * (s / (3. * 256.))
    }

    // 后轴参考点取左右轮的平均高程。接缝只有 C²，坡度带来的行程增量
    // 单独用中点积算，不在接缝处使用需要四阶光滑的辛普森余项。
    pub fn distance(self, s: f64) -> f64 {
        self.distance_for(self.plan.body(), s)
    }

    fn distance_for(self, vehicle: Body, s: f64) -> f64 {
        let base = self.planar(s);
        if self.surface.rise() == 0. {
            return base;
        }
        let step = s / 512.;
        let mut extra = 0.;
        for i in 0..512 {
            let offset = (f64::from(i) + 0.5) * step;
            let t = offset / self.plan.length();
            let v = self.speed(t);
            let q = self.slope(t) / v;
            let dq = self.slope_rate(t) / (v * v * v);
            let rate = |b: f64| self.surface.jet(self.start + offset + b * q)[1] * (1. + b * dq);
            let g = 0.5 * (rate(vehicle.track / 2.) + rate(-vehicle.track / 2.));
            extra += g * g / (libm::sqrt(v * v + g * g) + v);
        }
        base + step * extra
    }

    pub fn invert(self, um: u64) -> f64 {
        let target = um as f64 / 1_000_000.;
        let (mut a, mut b) = (0_f64, self.plan.length());
        for _ in 0..32 {
            let m = a.midpoint(b);
            if self.distance(m) < target {
                a = m;
            } else {
                b = m;
            }
        }
        // 行程对站位的导数至少为 1，残差也给出逆解的误差界。
        assert!((self.distance(a) - target).abs() < 1e-7);
        a
    }
}
