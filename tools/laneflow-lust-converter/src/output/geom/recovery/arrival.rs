//! 保留原始端点弦及其切向，删除或对齐紧邻真实到达站位的发射折点。

use super::*;
use crate::ModelFault;

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ArrivalKnotEvidence {
    pub(crate) removed_program_knots: Vec<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    aligned_knots: Vec<knot::Edit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in crate::output) paired_lane: Option<String>,
    /// 按共线对齐时，新旧折点到对方折线的最大垂距（规范坐标）。
    #[serde(skip_serializing_if = "Option::is_none")]
    collinear_offset_m: Option<f64>,
    original_fit_m: quality::Fit,
    reference_fit_m: quality::Fit,
    candidate_fit_m: quality::Fit,
    absolute_fit_m: quality::Fit,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mapped_midpoint_retains_both_endpoint_chords_and_both_reference_fits() {
        let source = [[1198.53, 0., 3786.36], [1203.99, 0., 3759.11]];
        let clamp = Some([0.18654943776919908, 0., -0.9824455747103733]);
        let original = repair_curve(&source, clamp, None, None, None).unwrap();
        let line = line_points(&original.program).unwrap();
        let length = line.windows(2).map(|w| norm(sub(w[1], w[0]))).sum::<f64>();
        let proposal = refit(&source, [clamp, None], &original.program, &[length / 2.])
            .unwrap()
            .unwrap();
        let new = line_points(&proposal.repaired.program).unwrap();
        assert_eq!(line[..2], new[..2]);
        assert_eq!(line[line.len() - 2..], new[new.len() - 2..]);
        assert_eq!(new.len() + 1, line.len());
        assert!(
            proposal
                .evidence
                .candidate_fit_m
                .within(proposal.evidence.original_fit_m)
        );
        assert!(
            proposal
                .evidence
                .candidate_fit_m
                .within(proposal.evidence.reference_fit_m)
        );
        assert!(
            refit(&source, [clamp, None], &original.program, &[0.2])
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn collinear_knot_on_an_endpoint_chord_moves_onto_the_station() {
        let program = |points: &[Vec3]| {
            let mut sink = EmissionSink::new(points[0]);
            for &point in &points[1..] {
                sink.push(point).unwrap();
            }
            re::RoadEditingCurveProgram::try_new(point3(points[0]).unwrap(), sink.segments).unwrap()
        };
        // 站位在 5 m，内点在 5.0625 m，它同时是两条端点弦的内侧端点。
        let straight = [[-5., 0., 0.], [0.0625, 0., 0.], [7.5, 0., 0.]];
        let fraction = [5. / 12.5];
        let original = program(&straight);
        assert!(
            refit(&straight, [None; 2], &original, &[5.])
                .unwrap()
                .is_none()
        );
        assert!(
            align(&straight, [None; 2], &original, &fraction, false)
                .unwrap()
                .is_none()
        );
        let proposal = align_collinear(&straight, [None; 2], &original, &fraction)
            .unwrap()
            .unwrap();
        let moved = line_points(&proposal.repaired.program).unwrap();
        assert_eq!(moved, [straight[0], [0.; 3], straight[2]]);
        assert_eq!(proposal.evidence.collinear_offset_m, Some(0.));
        assert_eq!(proposal.evidence.aligned_knots.len(), 1);

        // 内点偏出连线 5 mm 时，移动它会改变规范几何，不在这条规则之内。
        let bent = [[-5., 0., 0.], [0.0625, 0., 0.005], [7.5, 0., 0.]];
        assert!(
            align_collinear(&bent, [None; 2], &program(&bent), &fraction)
                .unwrap()
                .is_none()
        );
    }
}

#[derive(Clone, Debug)]
pub(in crate::output) struct ArrivalProgram {
    pub(in crate::output) repaired: RepairedCurve,
    pub(in crate::output) evidence: ArrivalKnotEvidence,
}

pub(in crate::output) fn refit(
    source: &[Vec3],
    clamps: [Option<Vec3>; 2],
    original: &re::RoadEditingCurveProgram,
    stations: &[f64],
) -> Result<Option<ArrivalProgram>> {
    if !(2..=MAX_SPANS + 1).contains(&source.len())
        || source.windows(2).any(|w| norm(sub(w[1], w[0])) <= 1e-9)
    {
        return Ok(None);
    }
    let Some(points) = line_points(original) else {
        return Ok(None);
    };
    let mut sink = EmissionSink::new(points[0]);
    let mut removed_program_knots = Vec::new();
    let mut arc = 0.;
    // 规范最小弦长及两个站位端点各半毫米的舍入余量。
    let near = f64::from(laneflow_static_contract::SPATIAL_MIN_SEGMENT_LENGTH_METERS) + 0.001;
    for (i, pair) in points.windows(2).enumerate() {
        let [dx, dy, dz] = sub(pair[1], pair[0]);
        arc += dx.hypot(dy).hypot(dz);
        let index = i + 1;
        if index >= 2 && index + 2 < points.len() && stations.iter().any(|s| (s - arc).abs() < near)
        {
            removed_program_knots.push(index);
        } else if sink.push(pair[1]).is_err() {
            return Ok(None);
        }
    }
    if removed_program_knots.is_empty() {
        return Ok(None);
    }
    review(
        source,
        clamps,
        points,
        sink,
        removed_program_knots,
        Vec::new(),
        None,
    )
}

/// 单个规范坐标的 `f32` 量化界。到相邻保留点连线的垂距不超过它的点，
/// 在规范坐标的分辨率内与该连线共线。
fn collinear_bound(points: &[Vec3]) -> f64 {
    points
        .iter()
        .flatten()
        .fold(0.0_f64, |bound, coordinate| bound.max(coordinate.abs()))
        * f64::from(f32::EPSILON)
}

/// 把紧邻映射站位的原程序内点沿车道移到该站位上，端点弦的内侧端点也在其列。
/// 只接受在量化容差内近似共线的移动：新旧折点各自到对方折线的垂距都不超过量化界，
/// 所以两端位置和端点弦方向不变，也不再与原程序比较拟合估计。
pub(in crate::output) fn align_collinear(
    source: &[Vec3],
    clamps: [Option<Vec3>; 2],
    original: &re::RoadEditingCurveProgram,
    fractions: &[f64],
) -> Result<Option<ArrivalProgram>> {
    if !(2..=MAX_ALIGNED_SPANS + 1).contains(&source.len())
        || source.windows(2).any(|w| norm(sub(w[1], w[0])) <= 1e-9)
    {
        return Ok(None);
    }
    let Some(points) = line_points(original).filter(|p| p.len() <= 512) else {
        return Ok(None);
    };
    let Some((adjusted, edits)) =
        knot::adjust(&points, fractions, knot::Action::AlignKnot, 1, |_, _| {
            Some(())
        })
    else {
        return Ok(None);
    };
    let canonical = |points: &[Vec3]| {
        points
            .iter()
            .map(|&p| quantize_vec3(p).map(f64::from))
            .collect::<Vec<_>>()
    };
    let (old, new) = (canonical(&points), canonical(&adjusted));
    let to_polyline = |p: Vec3, line: &[Vec3], k: usize| {
        distance_to_chord(p, line[k - 1], line[k]).min(distance_to_chord(p, line[k], line[k + 1]))
    };
    let mut offset = 0.0_f64;
    for k in 1..old.len() - 1 {
        if old[k] != new[k] {
            offset = offset
                .max(to_polyline(old[k], &new, k))
                .max(to_polyline(new[k], &old, k));
        }
    }
    if offset > collinear_bound(&old) {
        return Ok(None);
    }
    let mut sink = EmissionSink::new(points[0]);
    if adjusted[1..].iter().any(|&point| sink.push(point).is_err()) {
        return Ok(None);
    }
    review(
        source,
        clamps,
        points,
        sink,
        Vec::new(),
        edits,
        Some(offset),
    )
}

const MAX_ALIGNED_SPANS: usize = 12;

pub(in crate::output) fn align(
    source: &[Vec3],
    clamps: [Option<Vec3>; 2],
    original: &re::RoadEditingCurveProgram,
    fractions: &[f64],
    paired: bool,
) -> Result<Option<ArrivalProgram>> {
    if !(2..=MAX_ALIGNED_SPANS + 1).contains(&source.len())
        || source.windows(2).any(|w| norm(sub(w[1], w[0])) <= 1e-9)
    {
        return Ok(None);
    }
    let Some(points) = line_points(original).filter(|p| p.len() <= 512) else {
        return Ok(None);
    };
    let actions =
        std::iter::once(knot::Action::AlignKnot).chain(paired.then_some(knot::Action::ClearKnot));
    for action in actions {
        let Some((adjusted, edits)) = knot::adjust(&points, fractions, action, 2, |_, _| Some(()))
        else {
            continue;
        };
        let mut sink = EmissionSink::new(points[0]);
        if adjusted[1..].iter().any(|&point| {
            sink.push_for_profile(point, GeometryDirectionProfile::Compact5Deg)
                .is_err()
        }) {
            continue;
        }
        if let Some(candidate) = review(
            source,
            clamps,
            points.clone(),
            sink,
            Vec::new(),
            edits,
            None,
        )? {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

fn review(
    source: &[Vec3],
    clamps: [Option<Vec3>; 2],
    points: Vec<Vec3>,
    sink: EmissionSink,
    removed_program_knots: Vec<usize>,
    aligned_knots: Vec<knot::Edit>,
    collinear_offset_m: Option<f64>,
) -> Result<Option<ArrivalProgram>> {
    let repaired = RepairedCurve {
        program: re::RoadEditingCurveProgram::try_new(point3(points[0])?, sink.segments)?,
        quantized_arc_meters: sink.total_arc_meters,
    };
    let spans = repair_spans(source)?;
    let limit = if aligned_knots.is_empty() {
        MAX_SPANS
    } else {
        MAX_ALIGNED_SPANS
    };
    if spans.len() > limit {
        return Ok(None);
    }
    let controls = spans
        .iter()
        .enumerate()
        .map(|(i, s)| span_curve(i, s, clamps[0], clamps[1], &spans).map(controls))
        .collect::<Result<Vec<_>>>()?;
    let dense = reference_points(&controls);
    let canonical = |points: Vec<Vec3>| {
        points
            .into_iter()
            .map(|p| quantize_vec3(p).map(f64::from))
            .collect::<Vec<_>>()
    };
    let old = canonical(points);
    let new = canonical(line_points(&repaired.program).expect("line program"));
    let mut budget =
        Units(8_448 * (source.len() - 1) as u64 * (dense.len() + old.len() + 2 * new.len()) as u64);
    let mut fit = |p: &[Vec3]| {
        quality::review_fit(&line_controls(p), source, &mut budget).ok_or_else(|| {
            ModelFault::BudgetArrivalFit.because("arrival source fit budget exhausted")
        })
    };
    let original_fit_m = fit(&old)?;
    let candidate_fit_m = fit(&new)?;
    // 共线对齐只在量化容差内改动折线。估计器按整段对单条来源线段取上界，跨过来源折点时偏大，
    // 这里只记录两份参照，不用它们否决。
    let unchanged = collinear_offset_m.is_some();
    if !unchanged && !candidate_fit_m.within(original_fit_m) {
        return Ok(None);
    }
    let reference_fit_m = fit(&dense)?;
    if !unchanged && !candidate_fit_m.within(reference_fit_m) {
        return Ok(None);
    }
    let absolute_fit_m = quality::polyline_fit(&new, source, &mut budget).ok_or_else(|| {
        ModelFault::BudgetArrivalFit.because("arrival absolute fit budget exhausted")
    })?;
    Ok(Some(ArrivalProgram {
        repaired,
        evidence: ArrivalKnotEvidence {
            removed_program_knots,
            aligned_knots,
            paired_lane: None,
            collinear_offset_m,
            original_fit_m,
            reference_fit_m,
            candidate_fit_m,
            absolute_fit_m,
        },
    }))
}
