//! 保留原始端点弦及其切向，删除或对齐紧邻真实到达站位的发射折点。

use super::*;

#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ArrivalKnotEvidence {
    pub(crate) removed_program_knots: Vec<usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    aligned_knots: Vec<knot::Edit>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(in crate::output) paired_lane: Option<String>,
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
        if let Some(candidate) = review(source, clamps, points.clone(), sink, Vec::new(), edits)? {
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
        quality::review_fit(&line_controls(p), source, &mut budget)
            .ok_or_else(|| Error::SumoModel("arrival source fit budget exhausted".into()))
    };
    let original_fit_m = fit(&old)?;
    let candidate_fit_m = fit(&new)?;
    if !candidate_fit_m.within(original_fit_m) {
        return Ok(None);
    }
    let reference_fit_m = fit(&dense)?;
    if !candidate_fit_m.within(reference_fit_m) {
        return Ok(None);
    }
    let absolute_fit_m = quality::polyline_fit(&new, source, &mut budget)
        .ok_or_else(|| Error::SumoModel("arrival absolute fit budget exhausted".into()))?;
    Ok(Some(ArrivalProgram {
        repaired,
        evidence: ArrivalKnotEvidence {
            removed_program_knots,
            aligned_knots,
            paired_lane: None,
            original_fit_m,
            reference_fit_m,
            candidate_fit_m,
            absolute_fit_m,
        },
    }))
}
