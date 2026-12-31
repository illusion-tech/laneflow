//! 独立核对平直走廊上的五次横移。坐标沿向西站位 s、向北横距 z，单位米。
//! 从编制来源与车辆参数核实本算例的尺寸后方可使用。
use super::*;

pub(super) const LENGTH: f64 = 30.;
pub(super) const SEAM: f64 = 1.75;
pub(super) const ORIGIN: f64 = -55.;
pub(super) type Point = [f64; 2];
pub(super) type Bounds = [[f64; 2]; 2];

// 两侧站位误差各保留 1 毫米。两车道同层且在 z=1.75 米处无缝相接。
pub(super) fn inside([[a, b], [l, r]]: Bounds) -> bool {
    a > 25.001 && b < 74.999 && l > -1.75 && r < 5.25
}

// p = -dz/ds。两端之外沿各自的中心线直行。
fn slope(t: f64) -> f64 {
    let v = t * (1. - t);
    3.5 * v * v
}

fn speed(t: f64) -> f64 {
    libm::sqrt(1. + slope(t) * slope(t))
}

#[derive(Clone, Copy)]
pub(super) struct Pose {
    pub rear: Point,
    pub cos: f64,
    pub sin: f64,
}

impl Pose {
    pub fn point(self, a: f64, b: f64) -> Point {
        let [s, z] = self.rear;
        [
            s + a * self.cos + b * self.sin,
            z - a * self.sin + b * self.cos,
        ]
    }

    // 车身与公共边界的交点也须在已提交的侧向占用内。沿每条边线性裁切，
    // 因而每一侧的所有站位极值只可能在角点或下列交点上。
    pub fn clipped(self) -> [Option<Point>; 2] {
        let half = SMALL.width / 2.;
        let corners = [
            self.point(-SMALL.rear, half),
            self.point(SMALL.front, half),
            self.point(SMALL.front, -half),
            self.point(-SMALL.rear, -half),
        ];
        [1., -1.].map(|side| {
            let mut lo = f64::INFINITY;
            let mut hi = f64::NEG_INFINITY;
            for i in 0..4 {
                let [a, z] = corners[i];
                let [b, w] = corners[(i + 1) % 4];
                if (z - SEAM) * side >= 0. {
                    lo = lo.min(a);
                    hi = hi.max(a);
                }
                if (z - SEAM) * (w - SEAM) < 0. {
                    let s = a + (b - a) * ((SEAM - z) / (w - z));
                    lo = lo.min(s);
                    hi = hi.max(s);
                }
            }
            (lo <= hi).then_some([lo, hi])
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct Shift(pub f64);

impl Shift {
    pub fn at(self, offset: f64) -> Pose {
        let t = (offset / LENGTH).clamp(0., 1.);
        let v = 1. - t;
        // 直接用剩余权重，避免终点附近两个相近值相减。
        let z = 3.5 * v * v * v * (1. + 3. * t + 6. * t * t);
        let cos = 1. / speed(t);
        Pose {
            rear: [self.0 + offset, z],
            cos,
            sin: slope(t) * cos,
        }
    }

    pub fn span(self, lo: f64, hi: f64) -> Span {
        assert!(lo.is_finite() && hi.is_finite() && lo <= hi);
        let a = self.at(lo);
        let b = self.at(hi);
        let mid = self.at((LENGTH / 2.).clamp(lo, hi));
        // z 单调，sin 在半程达到最大，cos 在此达到最小。
        Span {
            s: [a.rear[0], b.rear[0]],
            z: [b.rear[1], a.rear[1]],
            cos: [mid.cos, a.cos.max(b.cos)],
            sin: [a.sin.min(b.sin), mid.sin],
        }
    }
}

pub(super) struct Span {
    s: Point,
    z: Point,
    cos: Point,
    sin: Point,
}

impl Span {
    // 以整个车体上的常量区间 a、b 对上述位姿界作线性组合。方向系数非负。
    pub fn cover(&self, [a, b]: Point, [l, r]: Point) -> Bounds {
        let product = |[l, r]: Point, [x, y]: Point| [(l * x).min(l * y), (r * x).max(r * y)];
        // 1 微米保护数值运算与独立行程反解的舍入。
        let sum =
            |[s, t]: Point, [u, v]: Point, [x, y]: Point| [s + u + x - 1e-6, t + v + y + 1e-6];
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
        self.cover(
            [-SMALL.rear, SMALL.front],
            [-SMALL.width / 2., SMALL.width / 2.],
        )
    }

    pub fn wheels(&self) -> [Bounds; 4] {
        let half = SMALL.track / 2.;
        std::array::from_fn(|i| {
            let a = [SMALL.wheelbase, 0.][i / 2];
            let b = [half, -half][i % 2];
            self.cover([a; 2], [b; 2])
        })
    }

    pub fn swept(&self) -> Swept {
        // 同时检查首拍取整段与清尾拍的余程，两者均可伸出横移参数域。
        assert!(self.wheels().into_iter().all(inside));
        let body = self.body();
        assert!(inside(body));
        let [[a, b], [lo, hi]] = body;
        Swept::bounds([ORIGIN - b, lo], [ORIGIN - a, hi])
    }
}

// 只在逐拍对照求真值，不用于取代静态闭区间检查。p 的前四阶导数绝对值
// 分别不超过 1.75、7、42、84，故 speed 关于 t 的四阶导数小于 1000。
// 256 等分的复合辛普森余项 <= 30*1000/(180*256^4) 米，低于 0.04 微米。
pub(super) fn distance(s: f64) -> f64 {
    let h = s / (LENGTH * 256.);
    let mut total = 1. + speed(s / LENGTH);
    for i in 1..256 {
        total += (if i % 2 == 0 { 2. } else { 4. }) * speed(h * f64::from(i));
    }
    total * (s / (3. * 256.))
}

pub(super) fn invert(um: u64) -> f64 {
    let target = um as f64 / 1_000_000.;
    let (mut a, mut b) = (0_f64, LENGTH);
    for _ in 0..32 {
        let m = a.midpoint(b);
        if distance(m) < target {
            a = m;
        } else {
            b = m;
        }
    }
    // 行程对站位的导数至少为 1，残差也给出逆解的误差界。
    assert!((distance(a) - target).abs() < 1e-7);
    a
}
