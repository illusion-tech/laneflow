//! 中心线之间的平面最近距离，用于判断两条路线上的车身是否可能相碰。

type Point = [f64; 3];

/// 两辆宽 2.5 m 的公交车并行时刚好相接的中心距。中心线比它近时车身可能相碰。
pub(crate) const BODY_CONTACT_METERS: f64 = 2.5;
/// 来源坐标给到厘米，读成浮点后相减的误差在 1e-12 m 量级。两条来源中心线算得的距离比
/// [`BODY_CONTACT_METERS`] 小不到这个值时，按恰好相距 2.5 m 处理。
const SOURCE_ROUNDING_METERS: f64 = 1e-6;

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
    closer_than(a, b, BODY_CONTACT_METERS)
}

/// 两条来源中心线是否确实相距不到 [`BODY_CONTACT_METERS`]。来源恰好相距 2.5 m 的两条线，
/// 读成浮点后可能算得略小于 2.5 m；差在 [`SOURCE_ROUNDING_METERS`] 以内的按不接触处理，
/// 发布后仍不得比 2.5 m 更近。
pub(crate) fn sources_touch(a: &[Point], b: &[Point]) -> bool {
    closer_than(a, b, BODY_CONTACT_METERS - SOURCE_ROUNDING_METERS)
}

fn closer_than(a: &[Point], b: &[Point], gap: f64) -> bool {
    if !Extent::of(a).within(Extent::of(b), gap) {
        return false;
    }
    let all = Extent::of(b);
    a.windows(2).any(|p| {
        let chord = Extent::of(p);
        chord.within(all, gap)
            && b.windows(2).any(|q| {
                chord.within(Extent::of(q), gap) && chords_closer([p[0], p[1]], [q[0], q[1]], gap)
            })
    })
}

/// 两段弦最近处是否比 `gap` 近。只比较平方，不求垂足坐标，免得恰好相距 `gap` 时因舍入
/// 算得更近。
fn chords_closer(a: [Point; 2], b: [Point; 2], gap: f64) -> bool {
    let flat = |[x, _, z]: Point| [x, z];
    let [a, b] = [a.map(flat), b.map(flat)];
    let side = |p: [f64; 2], [from, to]: [[f64; 2]; 2]| {
        (to[0] - from[0]) * (p[1] - from[1]) - (to[1] - from[1]) * (p[0] - from[0])
    };
    let apart = |x: f64, y: f64| (x > 0.0 && y < 0.0) || (x < 0.0 && y > 0.0);
    if apart(side(a[0], b), side(a[1], b)) && apart(side(b[0], a), side(b[1], a)) {
        return true;
    }
    let limit = gap * gap;
    let near = |p: [f64; 2], [from, to]: [[f64; 2]; 2]| {
        let along = [to[0] - from[0], to[1] - from[1]];
        let offset = [p[0] - from[0], p[1] - from[1]];
        let squared = along[0] * along[0] + along[1] * along[1];
        let projection = offset[0] * along[0] + offset[1] * along[1];
        if squared == 0.0 || projection <= 0.0 {
            offset[0] * offset[0] + offset[1] * offset[1] < limit
        } else if projection >= squared {
            let beyond = [p[0] - to[0], p[1] - to[1]];
            beyond[0] * beyond[0] + beyond[1] * beyond[1] < limit
        } else {
            // 垂足在弦内：垂距平方等于叉积平方除以弦长平方。
            let cross = along[0] * offset[1] - along[1] * offset[0];
            cross * cross < limit * squared
        }
    };
    // 不相交的两段，最近处必在某一端点上。
    near(a[0], b) || near(a[1], b) || near(b[0], a) || near(b[1], a)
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

    #[test]
    fn sources_exactly_at_the_contact_distance_do_not_touch() {
        // 十进制下恰好相距 2.50 m，浮点相减得 2.4999999999999996 m。
        let (low, high) = (
            line([-6.0, 1.60], [6.0, 1.60]),
            line([-2.0, 4.10], [2.0, 4.10]),
        );
        assert!(may_touch(&low, &high));
        assert!(!sources_touch(&low, &high));
        assert!(!sources_touch(
            &line([-6.0, 0.0], [6.0, 0.0]),
            &line([-2.0, 2.5], [2.0, 2.5])
        ));
        assert!(sources_touch(&low, &line([-2.0, 4.09], [2.0, 4.09])));
    }

    #[test]
    fn a_published_line_exactly_at_the_contact_distance_does_not_touch() {
        // 斜线 4x − 3y = 12.5 与原点恰好相距 2.5 m，垂足落在弦内；坐标在二进制下都能精确表示。
        let connection = line([0.0, 0.0], [3.0, 9.0]);
        let lane = line([-13.75, -22.5], [3.5, 0.5]);
        let split = [lane[0], [-4.75, 0.0, -10.5], lane[1]];
        let reversed = [lane[1], lane[0]];
        assert!(!may_touch(&connection, &lane));
        assert!(!may_touch(&connection, &split));
        assert!(!may_touch(&connection, &reversed));
        assert!(!may_touch(&lane, &connection));
        assert!(may_touch(&connection, &line([-13.75, -22.49], [3.5, 0.51])));
    }
}
