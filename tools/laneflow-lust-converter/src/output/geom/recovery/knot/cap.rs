//! 独立接头的外端切点。只缩短端弦，保持端点和端弦方向。
use super::*;

pub(in crate::output) fn align_cap(
    program: &re::RoadEditingCurveProgram,
    fraction: f64,
    start: bool,
) -> Option<re::RoadEditingCurveProgram> {
    let mut points = line_points(program)?;
    // 外端辅助点和用于消除舍入残差的内点必须与另一端的端弦分离。
    if points.len() < 5 || !blocked(&points, &[fraction]) {
        return None;
    }
    let last = points.len() - 1;
    let (end, knot, inner) = if start {
        (0, 1, 2)
    } else {
        (last, last - 1, last - 2)
    };
    let arc = Arcs::of(&points);
    let station = fraction * arc.mapped;
    let within = if start {
        station
    } else {
        arc.prefix[last] - station
    };
    let tangent = sub(points[knot], points[end]);
    let length = norm(tangent);
    if arc.closest(fraction).0 != knot || within <= MINIMUM || within >= length {
        return None;
    }
    // 移动点会改变折线全长，因此每次用原映射重算切点。
    for _ in 0..8 {
        let arc = Arcs::of(&points);
        let station = fraction * arc.mapped;
        let target = if start {
            station
        } else {
            arc.prefix[last] - station
        };
        let next = add(points[end], scale(tangent, target / length));
        if next == points[knot] {
            break;
        }
        points[knot] = next;
    }
    match_station(&mut points, fraction, knot, inner)?;
    let segments = points[1..]
        .iter()
        .map(|&p| point3(p).ok().map(re::RoadEditingCurveSegment::line))
        .collect::<Option<Vec<_>>>()?;
    re::RoadEditingCurveProgram::try_new_with_tangent(
        program.start(),
        segments,
        program.initial_tangent_xz(),
    )
    .ok()
}

/// 世界坐标的 f64 间隔可能大于站位的间隔。只在相邻内点的同一个 f32 格内
/// 微调全长。编译器的累计弧长与真实切点逐位相等才接受，绝不改写站位。
fn match_station(points: &mut [Vec3], fraction: f64, knot: usize, inner: usize) -> Option<()> {
    let gap = |p: &[Vec3]| Arcs::of(p).gap(fraction, knot);
    if gap(points) == 0. {
        return Some(());
    }
    for axis in [0, 2] {
        let base = points[inner][axis];
        let mut lo = base - 1e-6;
        let mut hi = base + 1e-6;
        points[inner][axis] = lo;
        let negative = gap(points) < 0.;
        for _ in 0..50 {
            let mid = (lo + hi) * 0.5;
            if mid == lo || mid == hi {
                break;
            }
            points[inner][axis] = mid;
            let residual = gap(points);
            if residual == 0. && (mid as f32).to_bits() == (base as f32).to_bits() {
                return Some(());
            }
            if (residual < 0.) == negative {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        points[inner][axis] = base;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_outer_ends_keep_the_real_cut_and_the_other_end_chord() {
        let p = |x| point3([x, 0., 0.]).unwrap();
        let source = re::RoadEditingCurveProgram::try_new(
            p(0.),
            [0.125, 0.5, 0.875, 1.]
                .map(|x| re::RoadEditingCurveSegment::line(p(x)))
                .into(),
        )
        .unwrap();
        for (start, u, k) in [(true, 0.109375, 1), (false, 0.890625, 3)] {
            let aligned = align_cap(&source, u, start).unwrap();
            let mut expected = line_points(&source).unwrap();
            expected[k][0] = u;
            assert_eq!(line_points(&aligned).unwrap(), expected);
            assert_eq!(Arcs::of(&expected).gap(u, k), 0.);
        }
        for u in [0.09, 0.125, 0.25, 0.49, 0.890625] {
            assert!(align_cap(&source, u, true).is_none());
        }
    }
}
