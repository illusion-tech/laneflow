//! 独立于生成流程的车道校验。
//!
//! 几何校验只看两样东西：来源折线，和从制品读回的发布点列。生成几何的代码怎样得到
//! 这些点列、是否自己核对过，都不影响这里的结论。到达位置的核对见 [`arrivals`]。

pub(crate) mod arrivals;
pub(crate) mod readback;

pub(crate) type Point = [f64; 2];

/// 发布点列离来源折线的最大横向距离，在发布顶点和各弦中点上取值。
///
/// 来源折线的首末弦向外延长后再求距离，所以沿车道方向伸出或缩短不计入。
/// 弦上其余位置没有取样，结果是真实最大值的下界。
pub(crate) fn lateral_deviation(published: &[Vec<Point>], source: &[Point]) -> f64 {
    if source.len() < 2 {
        return f64::NAN;
    }
    let last = source.len() - 2;
    let mut worst = 0.0_f64;
    let midpoints = published.iter().flat_map(|line| {
        line.windows(2).map(|chord| {
            [
                (chord[0][0] + chord[1][0]) * 0.5,
                (chord[0][1] + chord[1][1]) * 0.5,
            ]
        })
    });
    for point in published.iter().flatten().copied().chain(midpoints) {
        let mut nearest = f64::INFINITY;
        for (index, chord) in source.windows(2).enumerate() {
            let low = if index == 0 { f64::NEG_INFINITY } else { 0.0 };
            let high = if index == last { f64::INFINITY } else { 1.0 };
            nearest = nearest.min(distance_to_line(point, chord[0], chord[1], low, high));
        }
        worst = worst.max(nearest);
    }
    worst
}

/// 两组折线之间的最小距离。相交时为零。
pub(crate) fn min_distance(a: &[Vec<Point>], b: &[Vec<Point>]) -> f64 {
    let mut nearest = f64::INFINITY;
    for first in a.iter().flat_map(|line| line.windows(2)) {
        for second in b.iter().flat_map(|line| line.windows(2)) {
            nearest = nearest.min(segment_distance(
                [first[0], first[1]],
                [second[0], second[1]],
            ));
        }
    }
    nearest
}

fn distance_to_line(point: Point, from: Point, to: Point, low: f64, high: f64) -> f64 {
    let (dx, dy) = (to[0] - from[0], to[1] - from[1]);
    let squared = dx * dx + dy * dy;
    let along = if squared == 0.0 {
        0.0
    } else {
        (((point[0] - from[0]) * dx + (point[1] - from[1]) * dy) / squared).clamp(low, high)
    };
    libm::hypot(
        point[0] - from[0] - along * dx,
        point[1] - from[1] - along * dy,
    )
}

fn segment_distance(a: [Point; 2], b: [Point; 2]) -> f64 {
    let side = |p: Point, q: Point, r: Point| {
        (q[0] - p[0]) * (r[1] - p[1]) - (q[1] - p[1]) * (r[0] - p[0])
    };
    let (a0, a1, b0, b1) = (
        side(a[0], a[1], b[0]),
        side(a[0], a[1], b[1]),
        side(b[0], b[1], a[0]),
        side(b[0], b[1], a[1]),
    );
    if a0 * a1 < 0.0 && b0 * b1 < 0.0 {
        return 0.0;
    }
    [
        distance_to_line(a[0], b[0], b[1], 0.0, 1.0),
        distance_to_line(a[1], b[0], b[1], 0.0, 1.0),
        distance_to_line(b[0], a[0], a[1], 0.0, 1.0),
        distance_to_line(b[1], a[0], a[1], 0.0, 1.0),
    ]
    .into_iter()
    .fold(f64::INFINITY, f64::min)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deviation_is_lateral_and_ignores_extension_along_the_lane() {
        let source = [[0.0, 0.0], [100.0, 0.0], [200.0, 50.0]];
        // 贴着来源，只是首尾各伸出约 5 m。
        let extended = vec![vec![
            [-5.0, 0.0],
            [100.0, 0.0],
            [204.472_135_955, 52.236_067_977],
        ]];
        assert!(lateral_deviation(&extended, &source) < 1e-6);
        // 折点内侧 12.5 m 处的一个顶点：离第二条弦所在直线更近。
        let inside = vec![vec![[100.0, 12.5]]];
        let to_second_chord = 12.5 * 100.0 / libm::hypot(100.0_f64, 50.0);
        assert!((lateral_deviation(&inside, &source) - to_second_chord).abs() < 1e-9);
        // 两个顶点都在来源上、中间削掉折角的一条弦，由弦中点量出偏离。
        let cut = vec![vec![[50.0, 0.0], [150.0, 25.0]]];
        assert!((lateral_deviation(&cut, &source) - to_second_chord).abs() < 1e-9);
    }

    #[test]
    fn distance_between_lanes_is_exact_for_parallel_touching_and_crossing_lines() {
        let a = vec![vec![[0.0, 0.0], [100.0, 0.0]]];
        let parallel = vec![vec![[100.0, 3.3], [0.0, 3.3]]];
        assert!((min_distance(&a, &parallel) - 3.3).abs() < 1e-12);
        // 对向车道的发布几何在中段靠过来。
        let bent = vec![
            vec![[100.0, 3.3], [50.0, 2.4]],
            vec![[50.0, 2.4], [0.0, 3.3]],
        ];
        assert!((min_distance(&a, &bent) - 2.4).abs() < 1e-12);
        let crossing = vec![vec![[100.0, 3.3], [50.0, -1.0], [0.0, 3.3]]];
        assert_eq!(min_distance(&a, &crossing), 0.0);
    }
}
