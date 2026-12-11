//! 按来源顺序证明两条空间折线的全程偏差。

type Point = [f64; 3];

pub(super) const MAX_DEVIATION_M: f64 = 0.5;
pub(super) const MAX_ANCHOR_M: f64 =
    laneflow_compiler::GeometryAccuracyProfile::Balanced5Cm.position_error_target_meters();

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Deviation {
    /// 整条对应路径的距离上界，包含两条折线的 f64 运算余量。
    pub(super) upper_m: f64,
    /// 取得最大距离的首对站位，分别按各自折线的三维弧长归一化。
    pub(super) source_fraction: f64,
    pub(super) candidate_fraction: f64,
    /// 指定点与隐含首尾的距离上界。外边读回另含实际到达片段末点。
    pub(super) anchor_upper_m: f64,
}

fn sub(a: Point, b: Point) -> Point {
    std::array::from_fn(|i| a[i] - b[i])
}

fn dot(a: Point, b: Point) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn distance(a: Point, b: Point) -> f64 {
    let d = sub(a, b);
    dot(d, d).sqrt()
}

struct Line {
    knots: Vec<(f64, Point)>,
    next: usize,
    pad_m: f64,
}

impl Line {
    fn new(points: &[Point]) -> Result<Self, &'static str> {
        let mut knots = Vec::with_capacity(points.len());
        let mut scale = 1.0_f64;
        let mut length = 0.0;
        for &point in points {
            for x in point {
                if !x.is_finite() {
                    return Err("non-finite source shape coordinate");
                }
                scale = scale.max(x.abs());
            }
            if let Some(&(_, previous)) = knots.last() {
                if point == previous {
                    continue;
                }
                let d = sub(point, previous);
                let squared = dot(d, d);
                if !squared.is_normal() {
                    return Err("unrepresentable source shape chord");
                }
                length += squared.sqrt();
            }
            knots.push((length, point));
        }
        if !length.is_finite() || length <= 0.0 {
            return Err("invalid source shape length");
        }
        for (s, _) in &mut knots {
            *s /= length;
        }
        if knots.windows(2).any(|w| w[0].0 >= w[1].0) {
            return Err("source shape station precision lost");
        }
        // 弦长累加与归一化造成 O(n ε) 的站位误差，换算成位置至多再乘全长。
        // 坐标差、区间插值及范数另按坐标量级留余量。短区间直接用原弦判断方向。
        let pad_m = 64.0 * f64::EPSILON * (scale + knots.len() as f64 * length);
        Ok(Self {
            knots,
            next: 1,
            pad_m,
        })
    }

    fn next_fraction(&self) -> f64 {
        self.knots[self.next].0
    }

    fn chord(&self) -> Point {
        sub(self.knots[self.next].1, self.knots[self.next - 1].1)
    }

    /// 调用者已检查该站位严格向前且不跨越下一折点。
    fn advance(&mut self, fraction: f64) -> Point {
        let (hi, b) = self.knots[self.next];
        if fraction == hi {
            self.next += 1;
            return b;
        }
        let (lo, a) = self.knots[self.next - 1];
        let t = (fraction - lo) / (hi - lo);
        std::array::from_fn(|i| a[i] + t * (b[i] - a[i]))
    }
}

/// 指定点为有序的 `[来源弧长分数, 候选弧长分数]`，可显式给出首尾。
/// 无指定点或全部为 `[t, t]` 时，全程按同一弧长分数对应。
///
/// 每对相邻指定点之间同步前进，在任一折点处细分。两边都严格递增且覆盖首尾，
/// 因而这个对应也给出反向覆盖。每个小区间内位置差为仿射函数，其范数上界
/// 在端点取得。方向用原弦点积检查，无法确定同向时拒绝。
///
/// 时间为两折线点数与指定点数之和的线性量级。两条折线分别建站位表，
/// 每步至少消耗一个折点或指定点。仅计 f64 运算余量，不含 f32 量化、
/// 切点取整或焊接的额外余量。调用者须传入焊前来源，分别检查送编和读回点列。
pub(super) fn measure(
    source: &[Point],
    candidate: &[Point],
    anchors: &[[f64; 2]],
) -> Result<Deviation, &'static str> {
    compare(source, candidate, anchors, true).map(|(d, _)| d)
}

/// 识别原生超差只看同站位距离。方向异常不能单独授予替换资格。
pub(super) fn native_distance(
    source: &[Point],
    published: &[Point],
) -> Result<(Deviation, f64), &'static str> {
    let (deviation, pad) = compare(source, published, &[], false)?;
    let lower = (deviation.upper_m.next_down() - 2.0 * pad).next_down();
    Ok((deviation, lower.max(0.)))
}

fn compare(
    source: &[Point],
    candidate: &[Point],
    mut anchors: &[[f64; 2]],
    require_forward: bool,
) -> Result<(Deviation, f64), &'static str> {
    let mut a = Line::new(source)?;
    let mut b = Line::new(candidate)?;
    let pad = a.pad_m + b.pad_m;
    let initial = distance(source[0], candidate[0]) + pad;
    if !initial.is_finite() {
        return Err("unrepresentable source shape deviation");
    }
    let mut result = Deviation {
        upper_m: initial,
        source_fraction: 0.0,
        candidate_fraction: 0.0,
        anchor_upper_m: initial,
    };
    if anchors.first() == Some(&[0.0; 2]) {
        anchors = &anchors[1..];
    }
    if anchors.last() == Some(&[1.0; 2]) {
        anchors = &anchors[..anchors.len() - 1];
    }
    let mut lo = [0.0; 2];
    for hi in anchors.iter().copied().chain(std::iter::once([1.0; 2])) {
        if !(0..2).all(|i| lo[i] < hi[i] && hi[i] <= 1.0) || (hi[0] == 1.0) != (hi[1] == 1.0) {
            return Err("invalid or unordered source shape anchors");
        }
        let mut prev = lo;
        while prev != hi {
            let next = [a.next_fraction().min(hi[0]), b.next_fraction().min(hi[1])];
            let pair = paired_knot(lo, hi, next);
            if !(0..2).all(|i| prev[i] < pair[i] && pair[i] <= next[i])
                || (pair[0] == hi[0]) != (pair[1] == hi[1])
            {
                return Err("source shape correspondence precision lost");
            }
            let (u, v) = (a.chord(), b.chord());
            let magnitude = dot(u.map(f64::abs), v.map(f64::abs));
            let margin = 16.0 * f64::EPSILON * magnitude.max(f64::MIN_POSITIVE);
            if require_forward && (!magnitude.is_finite() || dot(u, v) <= margin) {
                return Err("source shape chords do not advance in the same direction");
            }
            let upper = distance(a.advance(pair[0]), b.advance(pair[1])) + pad;
            if !upper.is_finite() {
                return Err("unrepresentable source shape deviation");
            }
            if upper > result.upper_m {
                result.upper_m = upper;
                result.source_fraction = pair[0];
                result.candidate_fraction = pair[1];
            }
            if pair == hi {
                result.anchor_upper_m = result.anchor_upper_m.max(upper);
            }
            prev = pair;
        }
        lo = hi;
    }
    Ok((result, pad))
}

fn paired_knot(lo: [f64; 2], hi: [f64; 2], next: [f64; 2]) -> [f64; 2] {
    if lo[0] == lo[1] && hi[0] == hi[1] {
        return [next[0].min(next[1]); 2];
    }
    let t = |i: usize| (next[i] - lo[i]) / (hi[i] - lo[i]);
    let progress = [t(0), t(1)];
    let first = progress[0].min(progress[1]);
    std::array::from_fn(|i| {
        if progress[i] == first {
            next[i]
        } else {
            lo[i] + first * (hi[i] - lo[i])
        }
    })
}

/// 用真实发布坐标核对有序的内部站位。切片后的折线按相同分数插值得到的点
/// 可能偏离实际片段末点，因此这项检查独立于全程的等分数对应。
pub(super) fn interior_anchor_upper_m(
    source: &[Point],
    anchors: &[(f64, Point)],
) -> Result<f64, &'static str> {
    let mut line = Line::new(source)?;
    let mut previous = 0.0;
    let mut upper = 0.0_f64;
    for &(fraction, published) in anchors {
        if !(previous < fraction && fraction < 1.0) {
            return Err("invalid or unordered published anchor");
        }
        while line.next_fraction() < fraction {
            line.next += 1;
        }
        let source_point = line.advance(fraction);
        let scale = published.into_iter().map(f64::abs).fold(1.0_f64, f64::max);
        // 来源余量含弧长归一化与毫米站位换算。发布的 f32 原值已无损提升。
        let bound = distance(source_point, published) + line.pad_m + 64.0 * f64::EPSILON * scale;
        if !bound.is_finite() {
            return Err("invalid published anchor coordinate or deviation");
        }
        upper = upper.max(bound);
        previous = fraction;
    }
    Ok(upper)
}

#[cfg(test)]
mod tests {
    use super::*;

    const STRAIGHT: [Point; 2] = [[0.0; 3], [4.0, 0.0, 0.0]];

    #[test]
    fn covers_both_sets_of_knots_including_elevation() {
        let crest = [STRAIGHT[0], [2.0, 0.52, 0.0], STRAIGHT[1]];
        let forward = measure(&STRAIGHT, &crest, &[]).unwrap();
        assert_eq!(forward, measure(&crest, &STRAIGHT, &[]).unwrap());
        assert_eq!(forward.source_fraction, 0.5);
        assert_eq!(forward.candidate_fraction, 0.5);
        assert!((0.52..0.520_001).contains(&forward.upper_m));
        assert!(forward.anchor_upper_m < 1e-9);
        let specified = measure(&STRAIGHT, &crest, &[[0.5; 2]]).unwrap();
        assert_eq!(specified.anchor_upper_m, forward.upper_m);
    }

    #[test]
    fn covers_an_interior_anchor_between_knots_in_both_directions() {
        let split = [STRAIGHT[0], [2.0, 0.0, 0.0], STRAIGHT[1]];
        let deviation = measure(&STRAIGHT, &split, &[[0.0; 2], [0.25, 0.375], [1.0; 2]]).unwrap();
        assert_eq!(deviation.source_fraction, 0.25);
        assert_eq!(deviation.candidate_fraction, 0.375);
        assert_eq!(deviation.anchor_upper_m, deviation.upper_m);
        assert!((0.5..0.500_001).contains(&deviation.upper_m));
        let reverse = measure(&split, &STRAIGHT, &[[0.375, 0.25]]).unwrap();
        assert_eq!(reverse.upper_m, deviation.upper_m);
        assert_eq!(reverse.source_fraction, deviation.candidate_fraction);
    }

    #[test]
    fn rejects_backtracking_even_inside_the_source_segment() {
        let backwards = [
            STRAIGHT[0],
            [2.0, 0.0, 0.0],
            [1.999_999, 0.0, 0.0],
            STRAIGHT[1],
        ];
        assert!(measure(&STRAIGHT, &backwards, &[]).is_err());
        assert!(measure(&backwards, &STRAIGHT, &[]).is_err());
    }

    #[test]
    fn quantized_program_needs_its_own_proof() {
        let source = STRAIGHT.map(|[x, y, _]| [x, y, 4096.0]);
        let authored = [source[0], [2.0, 0.0, 4096.4999], source[1]];
        let readback = authored.map(|p| p.map(|x| f64::from(x as f32)));
        assert!(measure(&source, &authored, &[]).unwrap().upper_m < 0.5);
        assert!(measure(&source, &readback, &[]).unwrap().upper_m > 0.5);
    }

    #[test]
    fn actual_cut_can_miss_its_station_on_an_identical_centerline() {
        let source = [STRAIGHT[0], [1.0, 0.0, 0.0], STRAIGHT[1]];
        let cut = [f64::from(2.06_f32), 0.0, 0.0];
        let published = [STRAIGHT[0], cut, STRAIGHT[1]];
        let whole = measure(&source, &published, &[[0.5; 2]]).unwrap();
        assert!(whole.upper_m < 1e-9);
        let actual = interior_anchor_upper_m(&source, &[(0.25, source[1]), (0.5, cut)]).unwrap();
        assert!(actual > MAX_ANCHOR_M && actual > cut[0] - 2.0);
        assert!(interior_anchor_upper_m(&source, &[(0.5, cut), (0.25, source[1])]).is_err());
        assert!(interior_anchor_upper_m(&source, &[(0.5, [f64::NAN; 3])]).is_err());
    }

    #[test]
    fn rejects_invalid_shapes_and_unordered_or_incomplete_correspondence() {
        let repeated = [STRAIGHT[0], STRAIGHT[0], STRAIGHT[1]];
        assert!(measure(&STRAIGHT, &repeated, &[]).is_ok());
        assert!(measure(&STRAIGHT, &repeated[..2], &[]).is_err());
        assert!(measure(&[], &STRAIGHT, &[]).is_err());
        let invalid = [STRAIGHT[0], [f64::NAN, 0.0, 0.0]];
        assert!(measure(&invalid, &STRAIGHT, &[]).is_err());
        let lost = [STRAIGHT[0], STRAIGHT[1], [4.0, 1e-20, 0.0]];
        assert!(measure(&lost, &lost, &[]).is_err());
        for anchors in [
            [[0.1, 0.5], [0.2, 0.4]],
            [[0.1, 0.5], [0.2, 0.5]],
            [[0.0, 0.0], [0.1, 1.0]],
            [[0.0, 0.0], [f64::NAN, 0.5]],
            [[1.0, 1.0], [1.0, 1.0]],
        ] {
            assert!(measure(&STRAIGHT, &STRAIGHT, &anchors).is_err());
        }
    }
}
