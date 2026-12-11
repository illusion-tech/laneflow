//! 路口连续曲率连接的有界候选构造与规范离散。

use laneflow_compiler::{GeometryDirectionProfile, road_editing as re};

use super::{
    QUANTIZED_MIN_SEGMENT_METERS, SAMPLE_MAX_PIECES, SAMPLE_MAX_SAGITTA_METERS, Vec3, add, dot,
    norm, quantize_vec3, quantized_chord_meters, scale, sub, unit,
};

const MAX_ARC_SAMPLES: usize = 8_192;
/// 同时覆盖短端柄、均衡端柄和较长的曲率渐变区，单位为端点弦长。
const HANDLES: &[(f64, f64)] = &[
    (1.0 / 5.0, 2.0 / 5.0),
    (1.0 / 4.0, 9.0 / 32.0),
    (1.0 / 8.0, 9.0 / 64.0),
    (2.0 / 9.0, 8.0 / 27.0),
    (1.0 / 6.0, 1.0 / 3.0),
    (1.0 / 8.0, 1.0 / 8.0),
    (1.0 / 5.0, 3.0 / 10.0),
    (1.0 / 3.0, 4.0 / 9.0),
    (1.0 / 2.0, 2.0 / 3.0),
    (1.0 / 4.0, 1.0 / 4.0),
    (3.0 / 8.0, 3.0 / 4.0),
    (2.0 / 3.0, 1.0),
];
const CHORD_TARGETS_METERS: [f64; 6] = [0.15, 0.13, 0.11, 0.18, 0.21, 0.24];

/// 外部车道的接续约束。曲率向量是单位切向对弧长的导数，单位为米的倒数。
#[derive(Clone, Copy)]
pub(crate) struct Anchor {
    pub(crate) point: Vec3,
    pub(crate) tangent: Vec3,
    pub(crate) curvature: Vec3,
}

impl Anchor {
    fn normalized(mut self) -> Option<Self> {
        if !self
            .point
            .into_iter()
            .chain(self.tangent)
            .chain(self.curvature)
            .all(f64::is_finite)
        {
            return None;
        }
        let tangent_norm = norm(self.tangent);
        let curvature_norm = norm(self.curvature);
        if !tangent_norm.is_finite() || !curvature_norm.is_finite() {
            return None;
        }
        self.tangent = unit(self.tangent)?;
        if dot(self.tangent, self.curvature).abs() > curvature_norm * 1e-9 {
            return None;
        }
        Some(self)
    }

    fn controls(self, near: f64, far: f64, reverse: bool) -> [Vec3; 3] {
        let tangent = if reverse {
            scale(self.tangent, -1.0)
        } else {
            self.tangent
        };
        // 五次 Bézier 的首末端分别有 5 和 20 倍的一、二阶差分。
        // 两端切向相反时，弧长二阶导数的法向符号仍相同。
        [
            self.point,
            add(self.point, scale(tangent, near)),
            add(
                add(self.point, scale(tangent, far)),
                scale(self.curvature, 1.25 * near * near),
            ),
        ]
    }
}

/// 保留连续曲线，供调用方复核候选的车身扫掠和机动关系。
#[derive(Clone, Copy, Debug)]
pub(crate) struct Curve {
    controls: [Vec3; 6],
}

impl Curve {
    /// 在闭区间 $[0, 1]$ 内取曲线位置。
    pub(crate) fn at(self, t: f64) -> Vec3 {
        evaluate(self.controls, t)
    }

    /// 在闭区间 $[0, 1]$ 内取单位切向。
    #[cfg(test)]
    pub(crate) fn tangent_at(self, t: f64) -> Option<Vec3> {
        unit(evaluate(derivative(self.controls), t))
    }

    pub(crate) fn controls(self) -> [Vec3; 6] {
        self.controls
    }
}

/// 在两端车道位置、切向和曲率约束下，按确定性顺序构造五次 Bézier 候选。
/// 第二个回调参数是通过原点列、规范量化点列方向复核的离散弦链；调用方负责连续
/// 路幅、车型扫掠、交会和控制复核。有限候选池为空时，返回值不构成无解证明。
pub(crate) fn synthesize(
    start: Anchor,
    finish: Anchor,
    direction: GeometryDirectionProfile,
    accepts: impl FnMut(&Curve, &[Vec3]) -> bool,
) -> Option<(Curve, Vec<Vec3>)> {
    let mut next = 0;
    synthesize_from(start, finish, direction, &mut next, accepts)
}

/// 继续同一对接点的构形枚举，不再离散或复核已经取得结果的控制点组合。
pub(crate) fn synthesize_from(
    start: Anchor,
    finish: Anchor,
    direction: GeometryDirectionProfile,
    next: &mut usize,
    mut accepts: impl FnMut(&Curve, &[Vec3]) -> bool,
) -> Option<(Curve, Vec<Vec3>)> {
    let start = start.normalized()?;
    let finish = finish.normalized()?;
    let span = norm(sub(finish.point, start.point));
    if !span.is_finite() || span <= f64::from(QUANTIZED_MIN_SEGMENT_METERS) {
        return None;
    }
    for (index, curve) in control_candidates(start, finish, span)
        .enumerate()
        .skip(*next)
    {
        if let Some(points) = sample(curve, start, finish, direction)
            && accepts(&curve, &points)
        {
            *next = index + 1;
            return Some((curve, points));
        }
    }
    *next = HANDLES.len() * HANDLES.len();
    None
}

fn control_candidates(start: Anchor, finish: Anchor, span: f64) -> impl Iterator<Item = Curve> {
    HANDLES.iter().flat_map(move |&(near, far)| {
        let [p0, p1, p2] = start.controls(span * near, span * far, false);
        HANDLES.iter().map(move |&(near, far)| {
            let [p5, p4, p3] = finish.controls(span * near, span * far, true);
            Curve {
                controls: [p0, p1, p2, p3, p4, p5],
            }
        })
    })
}

/// 共用端点和切向的曲线在接点附近可能因量化交换次序。补试较长的规范弦，
/// 保留原曲线的弦高、最短弦、编译方向档与端向检查。
pub(crate) fn longer_chord_candidates(
    start: Anchor,
    finish: Anchor,
    direction: GeometryDirectionProfile,
) -> Vec<(Curve, Vec<Vec3>)> {
    const CHORD_TARGET_METERS: f64 = 0.65;
    let (Some(start), Some(finish)) = (start.normalized(), finish.normalized()) else {
        return Vec::new();
    };
    let span = norm(sub(finish.point, start.point));
    if !span.is_finite() || span <= f64::from(QUANTIZED_MIN_SEGMENT_METERS) {
        return Vec::new();
    }
    control_candidates(start, finish, span)
        .filter_map(|curve| {
            let stations = arc_stations(curve)?;
            let pieces = (*stations.last()? / CHORD_TARGET_METERS).round().max(1.0);
            if pieces > f64::from(SAMPLE_MAX_PIECES) {
                return None;
            }
            let points =
                sample_partition(curve, start, finish, direction, &stations, pieces as usize)?;
            Some((curve, points))
        })
        .collect()
}

/// 长转向候选的两处相对侧移和方向插值权重。侧移按各自弦长缩放，
/// 符号来自转向方向。所有布局都要经过完整扫掠和规范弦资格。
const TURN_LAYOUTS: [[f64; 4]; 4] = [
    [0.136, 0.018, 0.283, 0.404],
    [0.125, 0.020, 0.25, 0.375],
    [0.140, 0.015, 0.28, 0.40],
    [0.135, 0.0175, 0.285, 0.405],
];

fn turn_side(start: Anchor, finish: Anchor) -> Option<f64> {
    let entry = unit(start.tangent)?;
    let exit = unit(finish.tangent)?;
    let cross = entry[0] * exit[2] - entry[2] * exit[0];
    (entry[1] == 0.0
        && exit[1] == 0.0
        && start.point[1] == finish.point[1]
        && dot(entry, exit) <= std::f64::consts::FRAC_1_SQRT_2
        && cross.abs() > 1e-6)
        .then(|| cross.signum())
}

pub(crate) fn may_try_piecewise_turn(start: Anchor, finish: Anchor) -> bool {
    turn_side(start, finish).is_some()
}

/// 三段分别是连续曲率曲线；两处中间锚点的弧长曲率均为零，且位置和方向共享。
/// 出口参考点只塑造第一段，最终接点仍取调用者给定的位置和方向。
/// 返回三段各自的控制点和拼接后的点列。
pub(crate) fn synthesize_piecewise_turn(
    start: Anchor,
    reference_exit: Vec3,
    finish: Anchor,
    direction: GeometryDirectionProfile,
    mut accepts: impl FnMut(&Curve, &[Vec3]) -> bool,
) -> Option<(Vec<[Vec3; 6]>, Vec<Vec3>)> {
    let side = turn_side(start, finish)?;
    let chord = sub(reference_exit, start.point);
    let forward = unit(chord)?;
    let exit = unit(finish.tangent)?;
    let normal = |d: Vec3| [-d[2], 0.0, d[0]];
    let heading = |weight| add(scale(forward, weight), scale(exit, 1.0 - weight));
    for [first_lateral, second_lateral, first_heading, second_heading] in TURN_LAYOUTS {
        let middle = Anchor {
            point: add(
                add(start.point, scale(chord, 0.55)),
                scale(normal(chord), -side * first_lateral),
            ),
            tangent: heading(first_heading),
            curvature: [0.0; 3],
        };
        let rest = sub(finish.point, middle.point);
        let corner = Anchor {
            point: add(
                add(middle.point, scale(rest, 0.5)),
                scale(normal(rest), -side * second_lateral),
            ),
            tangent: heading(second_heading),
            curvature: [0.0; 3],
        };
        let mut joined = Vec::new();
        let mut pieces = Vec::with_capacity(3);
        for [from, to] in [[start, middle], [middle, corner], [corner, finish]] {
            let Some((curve, points)) = synthesize(from, to, direction, |curve, points| {
                accepts_piece_join(direction, &joined, points) && accepts(curve, points)
            }) else {
                joined.clear();
                break;
            };
            pieces.push(curve.controls());
            let skip = usize::from(!joined.is_empty());
            joined.extend_from_slice(&points[skip..]);
        }
        if !joined.is_empty() {
            return Some((pieces, joined));
        }
    }
    None
}

fn accepts_piece_join(
    direction: GeometryDirectionProfile,
    previous: &[Vec3],
    next: &[Vec3],
) -> bool {
    if previous.is_empty() {
        return true;
    }
    let [.., a, b] = previous else {
        return false;
    };
    let [c, d, ..] = next else {
        return false;
    };
    if b != c || previous.len() + next.len() - 2 > SAMPLE_MAX_PIECES as usize {
        return false;
    }
    let quantize = |point: Vec3| quantize_vec3(point).map(f64::from);
    re::accepts_line_join(direction, sub(*b, *a), sub(*d, *c))
        && re::accepts_line_join(
            direction,
            sub(quantize(*b), quantize(*a)),
            sub(quantize(*d), quantize(*c)),
        )
}
fn derivative(controls: [Vec3; 6]) -> [Vec3; 5] {
    std::array::from_fn(|i| scale(sub(controls[i + 1], controls[i]), 5.0))
}

fn evaluate<const N: usize>(mut points: [Vec3; N], t: f64) -> Vec3 {
    for count in (1..N).rev() {
        for i in 0..count {
            points[i] = interpolate(points[i], points[i + 1], t);
        }
    }
    points[0]
}

fn interpolate(a: Vec3, b: Vec3, t: f64) -> Vec3 {
    add(a, scale(sub(b, a), t))
}

fn split(mut points: [Vec3; 6], t: f64) -> ([Vec3; 6], [Vec3; 6]) {
    let mut left = [points[0]; 6];
    let mut right = [points[5]; 6];
    for count in (1..=5).rev() {
        for i in 0..count {
            points[i] = interpolate(points[i], points[i + 1], t);
        }
        left[6 - count] = points[0];
        right[count - 1] = points[count - 1];
    }
    (left, right)
}

fn arc_stations(curve: Curve) -> Option<Vec<f64>> {
    // 速度不超过导函数控制向量的最大范数。按该界分割弧长索引。
    let speed_bound = derivative(curve.controls)
        .into_iter()
        .map(norm)
        .fold(0.0, f64::max);
    let subdivisions = (speed_bound / 0.04).ceil().max(8.0);
    if !subdivisions.is_finite() || subdivisions > MAX_ARC_SAMPLES as f64 {
        return None;
    }
    let n = subdivisions as usize;
    let mut stations = Vec::with_capacity(n + 1);
    let mut previous = curve.controls[0];
    stations.push(0.0);
    let mut total = 0.0;
    for i in 1..=n {
        let next = curve.at(i as f64 / n as f64);
        total += norm(sub(next, previous));
        stations.push(total);
        previous = next;
    }
    (total.is_finite() && total > 0.0).then_some(stations)
}

fn at_station(stations: &[f64], station: f64) -> f64 {
    let upper = stations
        .partition_point(|&s| s < station)
        .min(stations.len() - 1);
    let lower = upper.saturating_sub(1);
    let length = stations[upper] - stations[lower];
    let fraction = if length > 0.0 {
        (station - stations[lower]) / length
    } else {
        0.0
    };
    (lower as f64 + fraction) / (stations.len() - 1) as f64
}

fn sample(
    curve: Curve,
    start: Anchor,
    finish: Anchor,
    direction: GeometryDirectionProfile,
) -> Option<Vec<Vec3>> {
    let stations = arc_stations(curve)?;
    let total = *stations.last()?;
    let mut tried = [0; CHORD_TARGETS_METERS.len()];
    for (target_index, target) in CHORD_TARGETS_METERS.into_iter().enumerate() {
        let pieces = (total / target).round().max(1.0);
        if pieces > f64::from(SAMPLE_MAX_PIECES) {
            continue;
        }
        let pieces = pieces as usize;
        if tried[..target_index].contains(&pieces) {
            continue;
        }
        tried[target_index] = pieces;
        if let Some(points) = sample_partition(curve, start, finish, direction, &stations, pieces) {
            return Some(points);
        }
    }
    None
}

fn sample_partition(
    curve: Curve,
    start: Anchor,
    finish: Anchor,
    direction: GeometryDirectionProfile,
    stations: &[f64],
    pieces: usize,
) -> Option<Vec<Vec3>> {
    let mut points = Vec::with_capacity(pieces + 1);
    points.push(start.point);
    let mut rest = curve.controls;
    let mut previous = 0.0;
    let mut authored_tangent = start.tangent;
    let mut canonical_tangent = start.tangent;
    let total = *stations.last()?;
    for i in 1..=pieces {
        let t = if i == pieces {
            1.0
        } else {
            at_station(stations, total * i as f64 / pieces as f64)
        };
        if t <= previous || t > 1.0 {
            return None;
        }
        let (section, right) = split(rest, (t - previous) / (1.0 - previous));
        let from = *points.last()?;
        let to = if i == pieces {
            finish.point
        } else {
            section[5]
        };
        let canonical_from = quantize_vec3(from);
        let canonical_to = quantize_vec3(to);
        let authored_delta = sub(to, from);
        let canonical_delta = sub(canonical_to.map(f64::from), canonical_from.map(f64::from));
        if !section_valid(
            &section,
            canonical_from.map(f64::from),
            canonical_to.map(f64::from),
        ) || quantized_chord_meters(canonical_from, canonical_to) <= QUANTIZED_MIN_SEGMENT_METERS
            || !re::accepts_line_join(direction, authored_tangent, authored_delta)
            || !re::accepts_line_join(direction, canonical_tangent, canonical_delta)
        {
            return None;
        }
        points.push(to);
        rest = right;
        previous = t;
        authored_tangent = authored_delta;
        canonical_tangent = canonical_delta;
    }
    (re::accepts_line_join(direction, authored_tangent, finish.tangent)
        && re::accepts_line_join(direction, canonical_tangent, finish.tangent))
    .then_some(points)
}

fn section_valid(section: &[Vec3; 6], from: Vec3, to: Vec3) -> bool {
    let chord = sub(to, from);
    let chord_squared = dot(chord, chord);
    if !chord_squared.is_finite() || chord_squared == 0.0 {
        return false;
    }
    // 凸包内每个点都在规范弦的邻域中，导函数在弦向上的投影严格为正。
    // 同时控制离散偏差并排除区间内回头、尖点和退化曲线。
    section.iter().all(|&c| {
        let t = (dot(sub(c, from), chord) / chord_squared).clamp(0.0, 1.0);
        norm(sub(c, interpolate(from, to, t))) <= SAMPLE_MAX_SAGITTA_METERS
    }) && section
        .windows(2)
        .all(|w| dot(sub(w[1], w[0]), chord) > 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn piecewise_turn_layout_mirrors_and_joins_canonical_chords() {
        let start = Anchor {
            point: [0.0, 0.0, 0.0],
            tangent: [-0.125, 0.0, -1.0],
            curvature: [0.0; 3],
        };
        let finish = Anchor {
            point: [23.0, 0.0, -19.0],
            tangent: [1.0, 0.0, -0.29],
            curvature: [0.0; 3],
        };
        let reference = [22.75, 0.0, -18.9275];
        let direction = GeometryDirectionProfile::Balanced2Deg;
        let (pieces, path) =
            synthesize_piecewise_turn(start, reference, finish, direction, |_, _| true)
                .expect("piecewise left turn");
        // 三段首尾相接，起点和终点就是两个接点。
        assert_eq!(pieces.len(), 3);
        assert_eq!(pieces[0][0], start.point);
        assert_eq!(pieces[2][5], finish.point);
        assert!(pieces.windows(2).all(|pair| pair[0][5] == pair[1][0]));
        let mirror = |[x, y, z]: Vec3| [x, y, -z];
        let mirror_anchor = |anchor: Anchor| Anchor {
            point: mirror(anchor.point),
            tangent: mirror(anchor.tangent),
            curvature: mirror(anchor.curvature),
        };
        let (_, mirrored) = synthesize_piecewise_turn(
            mirror_anchor(start),
            mirror(reference),
            mirror_anchor(finish),
            direction,
            |_, _| true,
        )
        .expect("piecewise right turn");
        assert_eq!(path.first(), Some(&start.point));
        assert_eq!(path.last(), Some(&finish.point));
        assert_eq!(
            mirrored,
            path.iter().copied().map(mirror).collect::<Vec<_>>()
        );
        assert!(path.windows(2).all(|w| quantized_chord_meters(
            quantize_vec3(w[0]),
            quantize_vec3(w[1])
        ) > QUANTIZED_MIN_SEGMENT_METERS));
        assert!(
            path.windows(3)
                .all(|w| accepts_piece_join(direction, &w[..2], &w[1..]))
        );
    }
    #[test]
    fn right_turn_has_exact_boundary_curvature_and_canonical_chords() {
        let start = Anchor {
            point: [4_096.0, 0.0, 4_096.0],
            tangent: [1.0, 0.0, 0.0],
            curvature: [0.0, 0.0, 0.0],
        };
        let finish = Anchor {
            point: [4_108.0, 0.0, 4_084.0],
            tangent: [0.0, 0.0, -1.0],
            curvature: [-0.04, 0.0, 0.0],
        };
        let mut checked = 0;
        let (curve, path) = synthesize(
            start,
            finish,
            GeometryDirectionProfile::Balanced2Deg,
            |_, _| {
                checked += 1;
                checked == 2
            },
        )
        .expect("bounded candidate search");
        assert_eq!(checked, 2);
        assert_eq!(path[0], start.point);
        assert_eq!(path.last(), Some(&finish.point));
        assert_eq!(curve.tangent_at(0.0), Some(start.tangent));
        assert_eq!(curve.tangent_at(1.0), Some(finish.tangent));
        let controls = curve.controls();
        let last_handle = norm(sub(controls[5], controls[4]));
        let end_curvature = (controls[3][0] - finish.point[0]) / (1.25 * last_handle * last_handle);
        assert!((end_curvature - finish.curvature[0]).abs() < 1e-11);
        let canonical: Vec<_> = path.into_iter().map(quantize_vec3).collect();
        assert!(
            canonical
                .windows(2)
                .all(|w| { quantized_chord_meters(w[0], w[1]) > QUANTIZED_MIN_SEGMENT_METERS }),
            "strict canonical chord length"
        );
        assert!(
            canonical.windows(3).all(|w| {
                let [a, b, c] = [w[0], w[1], w[2]].map(|p| p.map(f64::from));
                re::accepts_line_join(GeometryDirectionProfile::Balanced2Deg, sub(b, a), sub(c, b))
            }),
            "canonical weld directions"
        );
    }
}
