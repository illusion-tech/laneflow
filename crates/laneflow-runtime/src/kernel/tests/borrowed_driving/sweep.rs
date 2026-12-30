//! 以 LFCA 弦为单位，从后轴一拍的站位闭区间构造矩形扫掠。
//! 沿一根轴的极值只会出现在某端的角点。两车独立取区间，允许不同步到达。

use super::*;

#[derive(Clone, Copy)]
pub(super) struct Body {
    pub front: f64,
    pub rear: f64,
    pub width: f64,
    pub wheelbase: f64,
    pub track: f64,
}

pub(super) const SMALL: Body = Body {
    front: 3.75,
    rear: 0.75,
    width: 1.9,
    wheelbase: 2.6,
    track: 1.6,
};
pub(super) const BUS: Body = Body {
    front: 9.5,
    rear: 0.4,
    width: 2.55,
    wheelbase: 6.,
    track: 2.,
};

type Point = [f64; 2];

fn dot(a: Point, b: Point) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}
fn side([x, z]: Point) -> Point {
    [-z, x]
}
fn shift(p: Point, d: Point, s: f64) -> Point {
    [p[0] + d[0] * s, p[1] + d[1] * s]
}

struct Chord {
    start: Point,
    end: Point,
    direction: Point,
    from: f64,
    to: f64,
    error: f64,
}

pub(super) struct Track(Vec<Chord>);

impl Track {
    pub(super) fn read(root: &SharedNetworkRevision, p: &turn::PathProof, body: Body) -> Self {
        let pose = root.spatial().unwrap().lane_pose().unwrap();
        let mut chords = Vec::new();
        for (i, &id) in p.route_edges().iter().enumerate() {
            let lane = pose
                .lane_geometry(root.identity().ordinal(id).unwrap())
                .unwrap();
            let mut last = 0.;
            let station = |m: f64| {
                p.stations_mm[i] as f64
                    + m / f64::from(lane.arc_length_meters())
                        * (p.stations_mm[i + 1] - p.stations_mm[i]) as f64
            };
            for (points, segment) in lane.points().windows(2).zip(lane.segments()) {
                let a = points[0];
                let b = points[1];
                let end = f64::from(segment.cumulative_end_meters);
                let from = station(last);
                let to = station(end);
                assert!(to > from);
                let dx = f64::from(b.x) - f64::from(a.x);
                let dz = f64::from(b.z) - f64::from(a.z);
                let len = libm::hypot(dx, dz);
                let direction = [dx / len, dz / len];
                let mut error = 0.;
                for c in p
                    .correspondence
                    .iter()
                    .filter(|c| c.progress_mm[0] < to && c.progress_mm[1] > from)
                {
                    // 传播相同参数处的连续曲线偏差；不借用编制器的车身外包或路径对结论。
                    let radius = libm::hypot(body.width / 2., body.front.max(body.rear));
                    let extent = c.bounds.position_error + radius * c.bounds.heading_error;
                    assert!(extent.is_finite());
                    error = f64::max(error, extent);
                }
                chords.push(Chord {
                    start: [f64::from(a.x), f64::from(a.z)],
                    end: [f64::from(b.x), f64::from(b.z)],
                    direction,
                    from,
                    to,
                    error,
                });
                last = end;
            }
        }
        // 在折点处纳入两侧切向之间的整个转角。
        for i in 1..chords.len() {
            let a = chords[i - 1].direction;
            let b = chords[i].direction;
            let turn = libm::hypot(a[0] - b[0], a[1] - b[1])
                * libm::hypot(body.front.max(body.rear), body.width / 2.);
            chords[i - 1].error = chords[i - 1].error.max(turn);
            chords[i].error = chords[i].error.max(turn);
        }
        Self(chords)
    }

    pub(super) fn sweep(&self, body: Body, a: i64, b: i64) -> Vec<Swept> {
        let axle = |um: i64| um as f64 / 1_000. - body.front * 1_000.;
        let lo = axle(a.min(b));
        let hi = axle(a.max(b));
        let mut rows = Vec::new();
        let first = self.0.partition_point(|c| c.to < lo);
        for c in self.0[first..].iter().take_while(|c| c.from <= hi) {
            let point = |s: f64| {
                let t = ((s - c.from) / (c.to - c.from)).clamp(0., 1.);
                std::array::from_fn(|d| c.start[d] + t * (c.end[d] - c.start[d]))
            };
            let tail = shift(point(lo), c.direction, -body.rear);
            let head = shift(point(hi), c.direction, body.front);
            let axis = side(c.direction);
            let corners = [tail, head]
                .map(|v| {
                    [
                        shift(v, axis, -body.width / 2.),
                        shift(v, axis, body.width / 2.),
                    ]
                })
                .as_flattened()
                .to_vec();
            let swept = Swept {
                corners,
                direction: c.direction,
                error: c.error,
            };
            for at in [point(lo), point(hi)] {
                for wheel in [0., body.wheelbase] {
                    for offset in [-body.track / 2., body.track / 2.] {
                        let contact = shift(shift(at, c.direction, wheel), axis, offset);
                        for d in [axis, c.direction] {
                            let (min, max) = swept.project(d);
                            assert!((min..=max).contains(&dot(contact, d)));
                        }
                    }
                }
            }
            rows.push(swept);
        }
        assert!(!rows.is_empty(), "missing rear-axle trace at {lo}..{hi}");
        rows
    }
}

pub(super) struct Swept {
    corners: Vec<Point>,
    direction: Point,
    error: f64,
}

impl Swept {
    fn project(&self, d: Point) -> (f64, f64) {
        let mut lo = f64::INFINITY;
        let mut hi = f64::NEG_INFINITY;
        for &p in &self.corners {
            let v = dot(p, d);
            lo = lo.min(v);
            hi = hi.max(v);
        }
        // 数值余量只向外加，不去除浅接触。
        (lo - self.error - 1e-8, hi + self.error + 1e-8)
    }
    fn apart(&self, b: &Self) -> bool {
        [
            self.direction,
            side(self.direction),
            b.direction,
            side(b.direction),
        ]
        .into_iter()
        .any(|d| {
            let (lo, hi) = self.project(d);
            let (l, r) = b.project(d);
            hi < l || r < lo
        })
    }
}

pub(super) fn separated(a: &[Swept], b: &[Swept]) -> bool {
    a.iter().all(|x| b.iter().all(|y| x.apart(y)))
}

#[test]
fn a_positive_bumper_gap_alone_allows_side_contact_on_the_same_arc() {
    // 半径 12 m 的圆弧段有足够跨度。后轴相距车长加 1 mm，按真实切向求矩形的投影。
    let radius = 12.;
    let gap = 0.001;
    let delta = (SMALL.front + SMALL.rear + gap) / radius;
    let body = |angle: f64| {
        let direction = [libm::cos(angle), libm::sin(angle)];
        let axle = [radius * direction[1], radius * (1. - direction[0])];
        let corners = [-SMALL.rear, SMALL.front]
            .into_iter()
            .flat_map(|s| {
                [-SMALL.width / 2., SMALL.width / 2.]
                    .map(|d| shift(shift(axle, direction, s), side(direction), d))
            })
            .collect();
        Swept {
            corners,
            direction,
            error: 0.,
        }
    };
    let (a, b) = (body(0.), body(delta));
    for d in [
        a.direction,
        b.direction,
        side(a.direction),
        side(b.direction),
    ] {
        let (lo, hi) = a.project(d);
        let (l, h) = b.project(d);
        assert!(hi.min(h) - lo.max(l) > 0.01);
    }
    assert!(a.apart(&body(delta + 0.2)));
}

#[test]
fn crossing_between_two_separated_endpoints_is_detected() {
    let track = |direction: Point| {
        Track(vec![Chord {
            start: shift([0., 0.], direction, -10.),
            end: shift([0., 0.], direction, 10.),
            direction,
            from: -10_000.,
            to: 10_000.,
            error: 0.,
        }])
    };
    let a = track([1., 0.]);
    let b = track([0., 1.]);
    let cross = b.sweep(SMALL, 3_750_000, 3_750_000);
    for end in [-6_000_000, 13_000_000] {
        assert!(separated(&a.sweep(SMALL, end, end), &cross));
    }
    assert!(!separated(&a.sweep(SMALL, -6_000_000, 13_000_000), &cross));
}
