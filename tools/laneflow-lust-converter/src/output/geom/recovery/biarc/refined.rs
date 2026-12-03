//! 增加两端直段长度的取值，并在每一段圆弧上独立选择合格的规范弦链。
use super::*;

pub(super) fn parameters(first: &Control, last: &Control) -> Vec<Parameters> {
    let mut families = Vec::new();
    for start in 0..=8 {
        for end in 0..=8 {
            if start + end <= 11 {
                for tangent_ratio in [0.125, 0.25, 0.5, 1.0, 2.0, 4.0, 8.0] {
                    families.push(Parameters {
                        lead_fractions: [f64::from(start) / 16.0, f64::from(end) / 16.0],
                        tangent_ratio,
                    });
                }
            }
        }
    }
    // 两条前向切线共面且相交时，从交点沿两侧等距回退可得到一组圆角。
    let delta = sub(last[3], first[0]);
    let span = norm(delta);
    let (entry, exit) = (first[4], last[5]);
    let cosine = dot(entry, exit);
    let denominator = 1.0 - cosine * cosine;
    if denominator > 1e-8 {
        let from_entry = (dot(delta, entry) - cosine * dot(delta, exit)) / denominator;
        let to_exit = (dot(delta, exit) - cosine * dot(delta, entry)) / denominator;
        let residual = sub(delta, add(scale(entry, from_entry), scale(exit, to_exit)));
        if from_entry > 0.0 && to_exit > 0.0 && norm(residual) < 1e-6 * span {
            for i in 1..=32 {
                let setback = from_entry.min(to_exit) * f64::from(i) / 32.0;
                families.push(Parameters {
                    lead_fractions: [(from_entry - setback) / span, (to_exit - setback) / span],
                    tangent_ratio: 1.0,
                });
            }
        }
    }
    families
}

fn span_partitions(c: &Control, budget: &mut SearchBudget) -> Result<Vec<Vec<f64>>> {
    budget.sampling.sample(1)?;
    let angles = tangent_scan(c, &mut budget.sampling)?;
    let turn = angles.as_ref().map_or(0.0, |t| t[SCAN_STEPS]);
    let deviation = quality::chord_error(
        [c[0], c[1], c[2], c[3]],
        quantize_vec3(c[0]).map(f64::from),
        quantize_vec3(c[3]).map(f64::from),
    );
    // 弦偏差随等分段数近似按平方下降。估计只决定搜索次序，实际取点逐弦复核。
    let estimate = (turn / WELD_MAX_TURN_RAD)
        .ceil()
        .max((deviation / CHORD_ERROR_METERS).sqrt().ceil()) as u32;
    let counts = estimate.saturating_sub(2).max(1)..=estimate.saturating_add(5).min(MAX_PIECES);
    let mut accepted = Vec::new();
    for n in counts {
        let by_angle = angles.as_ref().map(|table| split_params(table, n));
        let uniform = (0..=n).map(|i| f64::from(i) / f64::from(n)).collect();
        for params in by_angle.into_iter().chain(std::iter::once(uniform)) {
            if accepted.last() == Some(&params) {
                continue;
            }
            budget.partition()?;
            let chords = params.windows(2).map(|p| (c, p[0], p[1]));
            if attempt(c[0], chords, [None, None], &mut budget.sampling)?.is_some() {
                accepted.push(params);
            }
        }
    }
    Ok(accepted)
}

pub(super) fn emit(
    shape: &Shape,
    clamps: [Option<Vec3>; 2],
    budget: &mut SearchBudget,
) -> Result<Option<RepairedCurve>> {
    let first_arc = usize::from(shape.parameters.lead_fractions[0] > 0.0);
    let left = span_partitions(&shape.curves[first_arc], budget)?;
    if left.is_empty() {
        return Ok(None);
    }
    let right = span_partitions(&shape.curves[first_arc + 1], budget)?;
    let straight: &[f64] = &[0.0, 1.0];
    for a in &left {
        for b in &right {
            let count = (a.len() - 1) + (b.len() - 1) + shape.curves.len() - 2;
            if count > MAX_PIECES as usize {
                continue;
            }
            budget.partition()?;
            let chords = shape.curves.iter().enumerate().flat_map(|(i, c)| {
                let params: &[f64] = if i == first_arc {
                    a
                } else if i == first_arc + 1 {
                    b
                } else {
                    straight
                };
                params.windows(2).map(move |p| (c, p[0], p[1]))
            });
            if let Some(program) =
                attempt(shape.curves[0][0], chords, clamps, &mut budget.sampling)?
            {
                return Ok(Some(program));
            }
        }
    }
    Ok(None)
}
