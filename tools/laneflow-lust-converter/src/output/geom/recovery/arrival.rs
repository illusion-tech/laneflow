//! 到达站位紧邻发射折点时，把站位设为折点。

use super::*;

/// 把到达站位设为折点时，被移去的原折点到新折线的垂距上限。
const REMOVED_KNOT_OFFSET_MAX_METERS: f64 = 0.01;

/// 把到达站位设为折点时，车道首末两条弦方向变化的上限（0.1°）。路口内车道的端向取自
/// 来源端弦，这个量与短弦上坐标量化带来的方向误差同一量级。
const END_CHORD_TURN_MAX_RAD: f64 = 0.1 * std::f64::consts::PI / 180.0;

/// 站位与折点相距不超过这个长度时视为落在折点上，与切点登记的吸附距离一致。
const ON_KNOT_METERS: f64 = 1e-6;

/// 到达切点切出的每一段是否都长于规范下限。站位落在折点上时复用折点，不切出新段；
/// 其余站位把所在的弦分成两段，按规范坐标量化后的长度和发射坐标的长度各核对一次，
/// 与编译器拒绝退化线段的规则一致。`stations` 按升序，是吸附到折点之前的站位。
pub(in crate::output) fn cuts_clear(
    program: &re::RoadEditingCurveProgram,
    stations: &[f64],
) -> bool {
    let Some(points) = line_points(program) else {
        return false;
    };
    let minimum = f64::from(laneflow_static_contract::SPATIAL_MIN_SEGMENT_LENGTH_METERS);
    let mut cuts = stations.iter().copied().peekable();
    let mut from = 0.0;
    for pair in points.windows(2) {
        let delta = sub(pair[1], pair[0]);
        let to = from + norm(delta);
        // 上一个断点：弦的起点，或这条弦上的前一个切点。
        let mut previous = pair[0];
        let mut after_cut = false;
        while let Some(station) = cuts.next_if(|&station| station <= to + ON_KNOT_METERS) {
            if (station - from).abs() <= ON_KNOT_METERS || (station - to).abs() <= ON_KNOT_METERS {
                continue;
            }
            let point = add(pair[0], scale(delta, (station - from) / (to - from)));
            if !long_enough(previous, point, minimum) {
                return false;
            }
            previous = point;
            after_cut = true;
        }
        if after_cut && !long_enough(previous, pair[1], minimum) {
            return false;
        }
        from = to;
    }
    cuts.next().is_none()
}

fn long_enough(from: Vec3, to: Vec3, minimum: f64) -> bool {
    norm(sub(to, from)) > minimum
        && quantized_chord_meters(quantize_vec3(from), quantize_vec3(to))
            > QUANTIZED_MIN_SEGMENT_METERS
}

/// 把紧邻折点的到达站位设为折点，并移去离它不足一条规范弦的原折点。
///
/// 新折点都取在原折线上，所以新折线不会离开原折线；被移去的原折点到新折线的垂距
/// 不超过 [`REMOVED_KNOT_OFFSET_MAX_METERS`]。车道两端的位置不变，首末两条弦的方向
/// 变化不超过 [`END_CHORD_TURN_MAX_RAD`]。`stations` 返回一个程序上全部到达切点的站位
/// （吸附到折点之前），与切点登记用同一套对应关系；折点位置按它迭代到与站位重合。
/// 返回调整后的程序时，最后一次调用 `stations` 用的就是这个程序。
///
/// 车道两端不是可调整的折点。紧邻端点的站位按它切出的首末段量化后的长度判断：
/// 长于规范下限时这个站位不需要调整，也不妨碍其他站位的调整；不长于下限时整条
/// 车道不调整，由编译器报出这个切点。
pub(in crate::output) fn station_knots(
    original: &re::RoadEditingCurveProgram,
    profile: GeometryDirectionProfile,
    mut stations: impl FnMut(&re::RoadEditingCurveProgram) -> Option<Vec<f64>>,
) -> Result<Option<RepairedCurve>> {
    let Some(points) = line_points(original).filter(|p| p.len() >= 3) else {
        return Ok(None);
    };
    let Some(targets) = stations(original) else {
        return Ok(None);
    };
    let minimum = f64::from(laneflow_static_contract::SPATIAL_MIN_SEGMENT_LENGTH_METERS);
    // 规范最小弦长，另留量化和取弦缩短的余量。
    let clear = minimum + 0.002;
    let prefix = |points: &[Vec3]| {
        let mut station = 0.0;
        std::iter::once(0.0)
            .chain(points.windows(2).map(|w| {
                station += norm(sub(w[1], w[0]));
                station
            }))
            .collect::<Vec<_>>()
    };
    // 站位到两侧内部折点的最近距离。
    let interior_gap = |knots: &[f64], station: f64| {
        let i = knots.partition_point(|&k| k < station);
        [i.checked_sub(1), Some(i)]
            .into_iter()
            .flatten()
            .filter(|&k| k > 0 && k + 1 < knots.len())
            .map(|k| (knots[k] - station).abs())
            .fold(f64::INFINITY, f64::min)
    };
    // 折线上给定站位处的点。
    let at = |line: &[Vec3], knots: &[f64], station: f64| {
        let i = knots
            .partition_point(|&k| k < station)
            .clamp(1, line.len() - 1);
        let t = (station - knots[i - 1]) / (knots[i] - knots[i - 1]);
        add(line[i - 1], scale(sub(line[i], line[i - 1]), t))
    };
    // 站位紧邻车道端点，且切出的首段或末段量化后不长于规范下限。
    let end_fragment_short = |line: &[Vec3], knots: &[f64], station: f64| {
        [0, line.len() - 1].into_iter().any(|end| {
            let gap = (knots[end] - station).abs();
            gap > ON_KNOT_METERS
                && gap < clear
                && quantized_chord_meters(
                    quantize_vec3(line[end]),
                    quantize_vec3(at(line, knots, station)),
                ) <= QUANTIZED_MIN_SEGMENT_METERS
        })
    };
    let old = prefix(&points);
    if targets
        .iter()
        .any(|&station| end_fragment_short(&points, &old, station))
    {
        return Ok(None);
    }
    let blocked = targets
        .iter()
        .copied()
        .enumerate()
        .filter(|&(_, station)| {
            let gap = interior_gap(&old, station);
            gap > ON_KNOT_METERS && gap < clear
        })
        .collect::<Vec<_>>();
    if blocked.is_empty() {
        return Ok(None);
    }
    let near = |j: usize| blocked.iter().any(|&(_, s)| (old[j] - s).abs() < clear);
    let last = points.len() - 1;
    let removed = (1..last).filter(|&j| near(j)).collect::<Vec<_>>();
    let mut positions = blocked.iter().map(|&(_, s)| s).collect::<Vec<_>>();
    for _ in 0..6 {
        // 保留的原折点和站位折点按沿原折线的位置归并。
        let mut merged = (0..points.len())
            .filter(|j| !removed.contains(j))
            .map(|j| (old[j], points[j], None))
            .chain(
                positions
                    .iter()
                    .enumerate()
                    .map(|(i, &s)| (s, at(&points, &old, s), Some(i))),
            )
            .collect::<Vec<_>>();
        merged.sort_by(|a, b| a.0.total_cmp(&b.0));
        let line = merged.iter().map(|m| m.1).collect::<Vec<_>>();
        let mut sink = EmissionSink::new(line[0]);
        if line[1..]
            .iter()
            .any(|&point| sink.push_for_profile(point, profile).is_err())
        {
            return Ok(None);
        }
        let repaired = RepairedCurve {
            program: re::RoadEditingCurveProgram::try_new(point3(line[0])?, sink.segments)?,
            quantized_arc_meters: sink.total_arc_meters,
        };
        let Some(mapped) = stations(&repaired.program).filter(|m| m.len() == targets.len()) else {
            return Ok(None);
        };
        let new = prefix(&line);
        let mut residual = 0.0_f64;
        for (k, m) in merged.iter().enumerate() {
            if let Some(i) = m.2 {
                let shift = mapped[blocked[i].0] - new[k];
                positions[i] += shift;
                residual = residual.max(shift.abs());
            }
        }
        if residual > 1e-9 {
            continue;
        }
        // 其余切点仍须离新折点足够远，或正好落在折点上。
        if mapped.iter().any(|&station| {
            let gap = interior_gap(&new, station);
            gap > ON_KNOT_METERS && gap < minimum + 0.001
                || end_fragment_short(&line, &new, station)
        }) {
            return Ok(None);
        }
        let outside = removed.iter().any(|&j| {
            let k = merged
                .partition_point(|m| m.0 < old[j])
                .clamp(1, line.len() - 1);
            distance_to_chord(points[j], line[k - 1], line[k]) > REMOVED_KNOT_OFFSET_MAX_METERS
        });
        // 首末弦的内侧端点被移去时，端弦换了终点，方向只允许有量化量级的变化。
        let end_chord = |p: &[Vec3], at: usize| unit(sub(p[at + 1], p[at]));
        let turned =
            [(0, 0), (last - 1, line.len() - 2)]
                .into_iter()
                .any(|(before, after)| {
                    match (end_chord(&points, before), end_chord(&line, after)) {
                        (Some(u), Some(v)) => angle_rad(u, v) > END_CHORD_TURN_MAX_RAD,
                        _ => true,
                    }
                });
        return Ok((!outside && !turned).then_some(repaired));
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_station_inside_an_arc_becomes_a_knot_on_the_original_line() {
        let source = [[0., 0., 0.], [60., 0., 0.], [60., 0., 40.]];
        let original = repair_curve(&source, Corners::Rounded, None, None, None, None).unwrap();
        let line = line_points(&original.program).unwrap();
        let length = |p: &[Vec3]| p.windows(2).map(|w| norm(sub(w[1], w[0]))).sum::<f64>();
        let profile = GeometryDirectionProfile::Balanced2Deg;
        let propose = |station: f64| {
            let fraction = station / length(&line);
            station_knots(&original.program, profile, |program| {
                Some(vec![fraction * length(&line_points(program)?)])
            })
            .unwrap()
        };

        // 站位在圆弧中部，离前一个折点 40 mm。
        let middle = line.len() / 2;
        let station = length(&line[..=middle]) + 0.04;
        let proposal = propose(station).unwrap();
        let new = line_points(&proposal.program).unwrap();
        assert_eq!(line[..2], new[..2]);
        assert_eq!(line[line.len() - 2..], new[new.len() - 2..]);
        // 站位两侧的原折点被移去，站位成为折点。
        assert_eq!(new.len() + 1, line.len());
        assert_eq!(line[..middle], new[..middle]);
        assert_eq!(line[middle + 2..], new[middle + 1..]);
        let residual = length(&new[..=middle]) - station / length(&line) * length(&new);
        assert!(residual.abs() < 1e-9, "{residual}");
        // 新折点在原折线上，被移去的两个折点离新折线不到 2 mm。
        assert!(distance_to_chord(new[middle], line[middle], line[middle + 1]) < 1e-9);
        for removed in [line[middle], line[middle + 1]] {
            let offset = distance_to_chord(removed, new[middle - 1], new[middle])
                .min(distance_to_chord(removed, new[middle], new[middle + 1]));
            assert!(offset < 0.002, "{offset}");
        }

        // 站位离折点超过一条规范弦时不需要调整。
        assert!(propose(20.).is_none());
        // 紧邻首弦内侧端点的站位：端点被移去，首弦改到站位为止，方向基本不变。
        let first = propose(length(&line[..2]) + 0.04).unwrap();
        let new = line_points(&first.program).unwrap();
        assert_eq!(new[0], line[0]);
        assert!(norm(sub(new[1], line[1])) > 0.03);
        let direction = |p: &[Vec3]| unit(sub(p[1], p[0])).unwrap();
        assert!(angle_rad(direction(&line), direction(&new)) < 1e-5);
        // 站位在车道起点 0.1 m 以内时没有可调整的折点。
        assert!(propose(0.05).is_none());
    }

    /// 20 m 直车道，7.800 m 处有一个共线点。
    fn straight_with_a_collinear_knot(stations: &[f64]) -> Option<Vec<Vec3>> {
        let source = [[0., 0., 0.], [7.8, 0., 0.], [20., 0., 0.]];
        let original = repair_curve(&source, Corners::Rounded, None, None, None, None).unwrap();
        assert_eq!(line_points(&original.program).unwrap(), source);
        station_knots(
            &original.program,
            GeometryDirectionProfile::Balanced2Deg,
            |_| Some(stations.to_vec()),
        )
        .unwrap()
        .map(|proposal| line_points(&proposal.program).unwrap())
    }

    #[test]
    fn a_legal_station_beside_the_lane_end_does_not_stop_other_adjustments() {
        // 7.777 m 的站位离共线点 23 mm，把这个点移到站位上。
        let moved = [[0., 0., 0.], [7.777, 0., 0.], [20., 0., 0.]];
        assert_eq!(straight_with_a_collinear_knot(&[7.777]).unwrap(), moved);
        // 再加一个离起点 101 mm 的站位：它切出的首段长于规范下限，不需要调整，
        // 也不妨碍 7.777 m 处的调整。末端同理。
        assert_eq!(
            straight_with_a_collinear_knot(&[0.101, 7.777]).unwrap(),
            moved
        );
        assert_eq!(
            straight_with_a_collinear_knot(&[0.101, 7.777, 19.899]).unwrap(),
            moved
        );
        // 只有紧邻端点的合法站位时没有要调整的折点。
        assert!(straight_with_a_collinear_knot(&[0.101, 19.899]).is_none());
    }

    #[test]
    fn cuts_are_clear_when_every_fragment_is_longer_than_the_minimum_chord() {
        let program = |points: &[Vec3]| {
            repair_curve(points, Corners::Rounded, None, None, None, None)
                .unwrap()
                .program
        };
        let line = program(&[[0., 0., 0.], [5.05, 0., 0.], [20., 0., 0.]]);
        // 离折点 101 mm 的切点合法；落在折点上的站位复用折点。
        assert!(cuts_clear(&line, &[5.151]));
        assert!(cuts_clear(&line, &[0.101, 4.949, 5.05, 19.899]));
        assert!(cuts_clear(&line, &[]));
        // 离折点、离车道端点或离另一个切点不足 100 mm 时不合法。
        assert!(!cuts_clear(&line, &[5.14]));
        assert!(!cuts_clear(&line, &[4.96]));
        assert!(!cuts_clear(&line, &[0.1]));
        assert!(!cuts_clear(&line, &[19.95]));
        assert!(!cuts_clear(&line, &[10., 10.09]));
        // 站位超出车道。
        assert!(!cuts_clear(&line, &[20.5]));
    }

    #[test]
    fn a_station_closer_to_the_lane_end_than_the_minimum_chord_is_not_adjusted() {
        // 离起点正好 100 mm：切出的首段不长于规范下限，没有可调整的折点。
        assert!(straight_with_a_collinear_knot(&[0.1, 7.777]).is_none());
        assert!(straight_with_a_collinear_knot(&[0.0995, 7.777]).is_none());
        // 离终点 99 mm 同理。
        assert!(straight_with_a_collinear_knot(&[7.777, 19.901]).is_none());
    }
}
