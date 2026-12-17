use super::{Encounter, MeetingKind, Point, Rejection, spend};

type Vector = [f64; 2];

fn delta(a: Vector, b: Vector) -> Vector {
    [a[0] - b[0], a[1] - b[1]]
}

fn dot(a: Vector, b: Vector) -> f64 {
    a[0] * b[0] + a[1] * b[1]
}

fn norm(v: Vector) -> f64 {
    dot(v, v).sqrt()
}

fn acute(x: Vector, y: Vector) -> bool {
    dot(x, y) > 32. * f64::EPSILON * norm(x) * norm(y)
}

fn cross(a: Vector, b: Vector) -> f64 {
    a[0] * b[1] - a[1] * b[0]
}

pub(super) struct Line {
    pub(super) chords: Vec<Chord>,
    /// 全长，单位米。弦上的站位按它归一化。
    pub(super) length: f64,
    pub(super) pad: f64,
}

#[derive(Clone, Copy)]
pub(super) struct Chord {
    points: [Vector; 2],
    stations: [f64; 2],
    fraction_pad: f64,
}

pub(super) struct Contact {
    pub(super) distance: f64,
    pub(super) closest: [f64; 2],
    pub(super) event: Option<Encounter>,
}

impl Line {
    pub(super) fn new(
        points: &[Point],
        width: f64,
        remaining: &mut usize,
    ) -> Result<Self, Rejection> {
        spend(remaining, points.len())?;
        if points.len() < 2 || !width.is_finite() || width <= 0. || width > f64::from(f32::MAX) {
            return Err(Rejection::InvalidGeometry);
        }
        let mut chords = Vec::new();
        let mut length = 0.;
        let mut scale = width.max(1.);
        let mut previous = [points[0][0], points[0][2]];
        for &[x, y, z] in points {
            // 此处只接受转换器的水平几何，不以高差推断立交。
            if y != 0. || !x.is_finite() || !z.is_finite() {
                return Err(Rejection::InvalidGeometry);
            }
            scale = scale.max(x.abs()).max(z.abs());
            if scale > f64::from(f32::MAX) {
                return Err(Rejection::InvalidGeometry);
            }
            let point = [x, z];
            if point == previous {
                continue;
            }
            let v = delta(point, previous);
            let squared = dot(v, v);
            if !squared.is_normal() {
                return Err(Rejection::Unproven);
            }
            let end = length + squared.sqrt();
            chords.push(Chord {
                points: [previous, point],
                stations: [length, end],
                fraction_pad: 0.,
            });
            length = end;
            previous = point;
        }
        if chords.is_empty() {
            return Err(Rejection::InvalidGeometry);
        }
        // 坐标差、投影、距离各取坐标量级的浮点余量；非负弧长累加和
        // 归一化的误差随弦数线性增长。精度不足以分辨两站位时拒绝。
        let pad = 128. * f64::EPSILON * (scale + chords.len() as f64 * length);
        for c in &mut chords {
            c.fraction_pad = pad / length;
            c.stations = c.stations.map(|s| s / length);
            if c.stations[1] - c.stations[0] <= 2. * c.fraction_pad {
                return Err(Rejection::Unproven);
            }
        }
        Ok(Line {
            chords,
            length,
            pad,
        })
    }

    pub(super) fn at_station(&self, station: f64) -> Vector {
        let next = self
            .chords
            .partition_point(|chord| chord.stations[1] < station);
        let chord = self.chords[next.min(self.chords.len() - 1)];
        let [first, last] = chord.stations;
        chord.point(((station - first) / (last - first)).clamp(0., 1.))
    }

    /// 离 `point` 最近的一处的归一化站位。
    fn nearest_station(&self, point: Vector) -> f64 {
        let mut best = (f64::INFINITY, 0.);
        for chord in &self.chords {
            let (distance, t) = chord.nearest(point);
            if distance < best.0 {
                best = (distance, chord.station(t));
            }
        }
        best.1
    }

    /// 直线段 `segment` 上每一点在本折线上的最近处，站位是否都在 `allowed` 内。
    ///
    /// 沿直线段先后取两点，它们的位移与各自最近处的位移内积非负。可能含最近处的各弦，连同它们
    /// 之间的弦，若都与直线段同向，最近处就沿本折线单调前进，核对两端便足够。本折线在附近折返时
    /// 不满足这一条件，除非这些弦整个在 `allowed` 内，否则返回 `Unproven`。
    pub(super) fn nearest_within(
        &self,
        segment: [Vector; 2],
        allowed: [f64; 2],
    ) -> Result<bool, Rejection> {
        let outside = |station: f64| station < allowed[0] || station > allowed[1];
        if segment.iter().any(|&p| outside(self.nearest_station(p))) {
            return Ok(false);
        }
        if segment[0] == segment[1] {
            return Ok(true);
        }
        // 点到弦的距离是凸函数，在直线段的端点取最大。直线段上任一点离本折线不超过 `bound`。
        let farthest = |c: &Chord| c.nearest(segment[0]).0.max(c.nearest(segment[1]).0);
        let bound = self
            .chords
            .iter()
            .map(farthest)
            .fold(f64::INFINITY, f64::min)
            + self.pad;
        let travel = Chord {
            points: segment,
            stations: [0., 1.],
            fraction_pad: 0.,
        };
        let candidate = |c: &Chord| c.distance(travel) <= bound;
        let first = self.chords.iter().position(candidate);
        let last = self.chords.iter().rposition(candidate);
        let (Some(first), Some(last)) = (first, last) else {
            return Err(Rejection::Unproven);
        };
        let [from, to] = [
            self.chords[first].stations[0],
            self.chords[last].stations[1],
        ];
        let monotone = || self.chords[first..=last].iter().all(|c| c.forward(travel));
        if (!outside(from) && !outside(to)) || monotone() {
            Ok(true)
        } else {
            Err(Rejection::Unproven)
        }
    }
}

impl Chord {
    fn vector(self) -> Vector {
        delta(self.points[1], self.points[0])
    }

    pub(super) fn forward(self, b: Self) -> bool {
        acute(self.vector(), b.vector())
    }

    // 点对沿各自的弦向外走时，平方距离的导数在本弦近端最小，
    // 且对另一弦的参数为仿射函数。只需检查另一弦的两个端点。
    pub(super) fn receding(self, b: Self) -> bool {
        b.points
            .iter()
            .all(|&p| acute(self.vector(), delta(p, self.points[1])))
            && self
                .points
                .iter()
                .all(|&p| acute(b.vector(), delta(b.points[0], p)))
    }

    pub(super) fn radial(self, origin: Vector, starts_at_join: bool) -> bool {
        let [a, b] = self.points;
        let (near, far) = if starts_at_join { (a, b) } else { (b, a) };
        near == origin || acute(delta(far, near), delta(near, origin))
    }

    pub(super) fn opposite(self, b: Self, origin: Vector) -> bool {
        self.points.iter().all(|&p| {
            p == origin
                || b.points
                    .iter()
                    .all(|&q| q == origin || acute(delta(p, origin), delta(origin, q)))
        })
    }

    pub(super) fn unfolded(self, b: Self) -> bool {
        let (x, y) = (self.vector(), b.vector());
        cross(x, y).abs() > 32. * f64::EPSILON * norm(x) * norm(y)
    }

    pub(super) fn aligned(self, b: Self) -> bool {
        let (x, y) = (self.vector(), b.vector());
        dot(x, y) - cross(x, y).abs() > 64. * f64::EPSILON * norm(x) * norm(y)
    }

    pub(super) fn point(self, t: f64) -> Vector {
        if t == 1. {
            return self.points[1];
        }
        let v = self.vector();
        [self.points[0][0] + t * v[0], self.points[0][1] + t * v[1]]
    }

    /// 弦落在归一化站位区间 `span` 内的部分。两者不相交时缩成离区间较近的端点。
    pub(super) fn clipped(self, span: [f64; 2]) -> [Vector; 2] {
        let [first, last] = self.stations;
        span.map(|station| self.point(((station - first) / (last - first)).clamp(0., 1.)))
    }

    /// 两条弦的最小距离，相交时为 0。
    fn distance(self, b: Self) -> f64 {
        let across = |c: Self, d: Self| {
            let [p, q] = d.points.map(|p| cross(c.vector(), delta(p, c.points[0])));
            p * q < 0.
        };
        if across(self, b) && across(b, self) {
            return 0.;
        }
        let ends = [(self, b), (b, self)].map(|(c, d)| d.points.map(|p| c.nearest(p).0));
        ends.into_iter().flatten().fold(f64::INFINITY, f64::min)
    }

    fn station(self, t: f64) -> f64 {
        if t == 1. {
            self.stations[1]
        } else {
            self.stations[0] + (self.stations[1] - self.stations[0]) * t
        }
    }

    pub(super) fn bound(self, t: f64, upper: bool) -> f64 {
        let s = self.station(t);
        if (s == 0. && t == 0.) || (s == 1. && t == 1.) {
            return s;
        }
        if upper {
            (s + self.fraction_pad).min(1.)
        } else {
            (s - self.fraction_pad).max(0.)
        }
    }

    pub(super) fn nearest(self, point: Vector) -> (f64, f64) {
        let v = self.vector();
        let t = (dot(delta(point, self.points[0]), v) / dot(v, v)).clamp(0., 1.);
        (norm(delta(point, self.point(t))), t)
    }

    // 只有严格分居两侧才认定内点相交。浮点符号不确定、内点相切、
    // 不同车道共线或折点恰好落在另一条弦上时，保留未证结果。
    fn sides(self, b: Self, pad: f64) -> [i8; 2] {
        let v = self.vector();
        let limit = norm(v) * pad;
        b.points.map(|p| {
            let area = cross(v, delta(p, self.points[0]));
            if area > limit {
                1
            } else if area < -limit {
                -1
            } else {
                0
            }
        })
    }

    pub(super) fn contact(self, b: Self, pad: f64) -> Result<Contact, Rejection> {
        let mut best = Contact {
            distance: f64::INFINITY,
            closest: [0.; 2],
            event: None,
        };
        for k in 0..2 {
            let (d, u) = b.nearest(self.points[k]);
            if d < best.distance {
                best.distance = d;
                best.closest = [k as f64, u];
            }
            let (d, t) = self.nearest(b.points[k]);
            if d < best.distance {
                best.distance = d;
                best.closest = [t, k as f64];
            }
        }
        for axis in 0..2 {
            let [p, q] = self.points.map(|v| v[axis]);
            let [r, s] = b.points.map(|v| v[axis]);
            if p.max(q) < r.min(s) || r.max(s) < p.min(q) {
                return Ok(best);
            }
        }
        let [s, t] = self.sides(b, pad);
        let [u, v] = b.sides(self, pad);
        if s * t == 1 || u * v == 1 {
            return Ok(best);
        }
        if s * t == -1 && u * v == -1 {
            let r = delta(b.points[0], self.points[0]);
            let det = cross(self.vector(), b.vector());
            let f = cross(r, b.vector()) / det;
            let g = cross(r, self.vector()) / det;
            if !(0. < f && f < 1. && 0. < g && g < 1.)
                || norm(delta(self.point(f), b.point(g))) > pad
            {
                return Err(Rejection::Unproven);
            }
            // 位移误差反投影到每侧弦长，放大量为交角正弦的倒数。
            let angle_scale = norm(self.vector()) * norm(b.vector()) / det.abs();
            let at = [self.station(f), b.station(g)];
            let error = [self, b].map(|c| {
                c.fraction_pad
                    + 4. * pad * angle_scale * (c.stations[1] - c.stations[0]) / norm(c.vector())
            });
            if (0..2).any(|i| at[i] <= error[i] || at[i] + error[i] >= 1.) {
                return Err(Rejection::Unproven);
            }
            return Ok(Contact {
                distance: 0.,
                closest: [f, g],
                event: Some(Encounter {
                    kind: MeetingKind::Crossing,
                    direction: det > 0.,
                    at,
                    error,
                }),
            });
        }
        for i in 0..2 {
            for j in 0..2 {
                if self.points[i] != b.points[j] {
                    continue;
                }
                let at = [self.stations[i], b.stations[j]];
                if at != [i as f64, j as f64] {
                    return Err(Rejection::Unproven);
                }
                let kind = match (i, j) {
                    (0, 0) => MeetingKind::Split,
                    (1, 1) => MeetingKind::Merge,
                    _ => MeetingKind::Join,
                };
                let direction = if kind == MeetingKind::Join {
                    // 接续时保持方向，确定没有共同覆盖的直线区段。
                    if !self.forward(b) && !self.unfolded(b) {
                        return Err(Rejection::Unproven);
                    }
                    i == 0
                } else {
                    if !self.unfolded(b) {
                        return Err(Rejection::Unproven);
                    }
                    cross(self.vector(), b.vector()) > 0.
                };
                return Ok(Contact {
                    distance: 0.,
                    closest: at,
                    event: Some(Encounter {
                        kind,
                        direction,
                        at,
                        error: [0.; 2],
                    }),
                });
            }
        }
        Err(Rejection::Unproven)
    }

    pub(super) fn declared_split(self, b: Self) -> Result<Contact, Rejection> {
        if self.points[0] != b.points[0] || !self.unfolded(b) {
            return Err(Rejection::Unproven);
        }
        Ok(Contact {
            distance: 0.,
            closest: [0., 0.],
            event: Some(Encounter {
                kind: MeetingKind::Split,
                direction: cross(self.vector(), b.vector()) > 0.,
                at: [self.stations[0], b.stations[0]],
                error: [0.; 2],
            }),
        })
    }
}
