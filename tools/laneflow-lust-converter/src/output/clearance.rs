//! 中心线之间的平面最近距离，用于判断两条路线上的车身是否可能相碰。

type Point = [f64; 3];

/// 两辆宽 2.5 m 的公交车并行时刚好相接的中心距。中心线比它近时车身可能相碰。
pub(crate) const BODY_CONTACT_METERS: f64 = 2.5;

/// 折线的平面外包框。
#[derive(Clone, Copy, Debug)]
pub(crate) struct Extent {
    low: [f64; 2],
    high: [f64; 2],
}

impl Extent {
    pub(crate) fn of<'a>(points: impl IntoIterator<Item = &'a Point>) -> Self {
        let mut extent = Self {
            low: [f64::INFINITY; 2],
            high: [f64::NEG_INFINITY; 2],
        };
        for &[x, _, z] in points {
            for (axis, value) in [x, z].into_iter().enumerate() {
                extent.low[axis] = extent.low[axis].min(value);
                extent.high[axis] = extent.high[axis].max(value);
            }
        }
        extent
    }

    /// 两个外包框之间的间隔小于 `gap` 时可能有相距小于 `gap` 的点。
    pub(crate) fn within(self, other: Self, gap: f64) -> bool {
        (0..2).all(|axis| {
            self.low[axis] - other.high[axis] < gap && other.low[axis] - self.high[axis] < gap
        })
    }
}

/// 两条中心线最近处的平面距离是否小于 [`BODY_CONTACT_METERS`]。按弦精确计算，不取样。
pub(crate) fn may_touch(a: &[Point], b: &[Point]) -> bool {
    let gap = BODY_CONTACT_METERS;
    if !Extent::of(a).within(Extent::of(b), gap) {
        return false;
    }
    let all = Extent::of(b);
    a.windows(2).any(|p| {
        let chord = Extent::of(p);
        chord.within(all, gap)
            && b.windows(2).any(|q| {
                chord.within(Extent::of(q), gap) && chord_distance([p[0], p[1]], [q[0], q[1]]) < gap
            })
    })
}

fn chord_distance(a: [Point; 2], b: [Point; 2]) -> f64 {
    let flat = |[x, _, z]: Point| [x, z];
    let [a, b] = [a.map(flat), b.map(flat)];
    let side = |p: [f64; 2], [from, to]: [[f64; 2]; 2]| {
        (to[0] - from[0]) * (p[1] - from[1]) - (to[1] - from[1]) * (p[0] - from[0])
    };
    let apart = |x: f64, y: f64| (x > 0.0 && y < 0.0) || (x < 0.0 && y > 0.0);
    if apart(side(a[0], b), side(a[1], b)) && apart(side(b[0], a), side(b[1], a)) {
        return 0.0;
    }
    let to_chord = |p: [f64; 2], [from, to]: [[f64; 2]; 2]| {
        let along = [to[0] - from[0], to[1] - from[1]];
        let offset = [p[0] - from[0], p[1] - from[1]];
        let squared = along[0] * along[0] + along[1] * along[1];
        let t = if squared > 0.0 {
            ((offset[0] * along[0] + offset[1] * along[1]) / squared).clamp(0.0, 1.0)
        } else {
            0.0
        };
        libm::hypot(offset[0] - t * along[0], offset[1] - t * along[1])
    };
    // 不相交的两段，最近处必在某一端点上。
    to_chord(a[0], b)
        .min(to_chord(a[1], b))
        .min(to_chord(b[0], a))
        .min(to_chord(b[1], a))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(from: [f64; 2], to: [f64; 2]) -> [Point; 2] {
        [from, to].map(|[x, z]| [x, 0.0, z])
    }

    #[test]
    fn bodies_may_touch_only_below_the_contact_distance() {
        let a = line([0.0, 0.0], [20.0, 0.0]);
        assert!(!may_touch(&a, &line([0.0, 2.5], [20.0, 2.5])));
        assert!(may_touch(&a, &line([0.0, 2.499], [20.0, 2.499])));
        // 交叉、首尾相接，以及只有端点靠近长弦中段。
        assert!(may_touch(&a, &line([10.0, -9.0], [10.0, 9.0])));
        assert!(may_touch(&a, &line([20.0, 0.0], [40.0, 0.0])));
        assert!(may_touch(&a, &line([10.0, 2.4], [10.0, 30.0])));
        assert!(!may_touch(&a, &line([10.0, 2.6], [10.0, 30.0])));
        // 外包框重叠而中心线相距较远。
        assert!(!may_touch(
            &line([0.0, 0.0], [20.0, 20.0]),
            &line([8.0, 0.0], [28.0, 20.0])
        ));
    }
}
