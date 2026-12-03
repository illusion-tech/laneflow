//! 在先前筛选过的水平支撑线折线上按米制偏移选择规范点。
use super::*;

const TRANSITIONS: u64 = 450_000;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Parameters {
    #[serde(flatten)]
    source_turn: source_turn::Parameters,
    metric_coordinates: bool,
    transition_limit_reached: bool,
}

pub(super) fn search(
    source: &[Vec3],
    clamps: [Option<Vec3>; 2],
    reference_arc: f64,
    old: quality::Fit,
    retained: Vec<source_turn::Ranked>,
    budget: &mut SearchBudget,
    pool: &mut ProposalPool,
) -> Result<Option<Error>> {
    let [Some(entry), Some(exit)] = clamps else {
        return Ok(None);
    };
    let mut remaining = TRANSITIONS;
    let mut stopped = false;
    let mut best = Vec::new();
    for item in retained {
        if remaining == 0 {
            stopped = true;
            break;
        }
        let mut points = item.points;
        let mut controls = line_controls(&points);
        let emit = |controls: &[Control], sampling: &mut Units| {
            attempt(
                source[0],
                controls.iter().map(|c| (c, 0., 1.)),
                clamps,
                sampling,
            )
        };
        let (repaired, metric_coordinates) =
            if let Some(repaired) = emit(&controls, &mut budget.sampling)? {
                (repaired, false)
            } else {
                let Some(rounded) = turn_rounding::metric_path(
                    &points,
                    [entry, exit],
                    &mut budget.sampling,
                    &mut remaining,
                    &mut stopped,
                )?
                else {
                    continue;
                };
                points = rounded;
                controls = line_controls(&points);
                let Some(repaired) = emit(&controls, &mut budget.sampling)? else {
                    continue;
                };
                (repaired, true)
            };
        let f = internal_turn::directed(&points, source, 2, &mut budget.fit)?;
        let r = internal_turn::directed(source, &points, 6, &mut budget.fit)?;
        let score = (f / old.curve_to_source_estimate_m.max(1e-10))
            .max(r / old.source_to_curve_estimate_m.max(1e-10));
        if !score.is_finite() || score > 1.12 {
            continue;
        }
        let pos = best.partition_point(|(s, _, _, _, _)| *s < score);
        if pos < 4 && best.get(pos).is_none_or(|(s, _, _, _, _)| *s != score) {
            best.insert(
                pos,
                (
                    score,
                    item.parameters,
                    metric_coordinates,
                    repaired,
                    controls,
                ),
            );
            best.truncate(4);
        }
    }
    for (_, source_turn, metric_coordinates, repaired, controls) in best {
        let fit = budget.fit(&controls, source)?;
        if fit.within(old) {
            let method = Parameters {
                source_turn,
                metric_coordinates,
                transition_limit_reached: stopped,
            };
            pool.insert(
                Proposal {
                    repaired,
                    controls,
                    factors: [0.; 2],
                    method: Some(RecoveryMethod::MetricChords(method)),
                    kept_knot: None,
                    score: fit.score(),
                },
                reference_arc,
            );
        }
    }
    Ok(stopped.then(|| Error::SumoModel("budget_stopped: metric chord transitions".into())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_turn_with_unequal_coordinate_precision_recovers_only_inside_the_junction() {
        let source = [
            [-5348.12, 771.85],
            [-5347.92, 773.11],
            [-5347.12, 774.49],
            [-5345.71, 775.99],
            [-5343.7, 777.61],
        ]
        .map(|[x, z]| [x, 1.5, z]);
        let clamps = [
            Some([-0.04228815356776119, 0., 0.9991054559293675]),
            Some([0.8221336846959466, 0., 0.569294479587029]),
        ];
        assert!(short_candidates(&source, clamps, true).unwrap().is_empty());
        let pool = candidates(&source, clamps).unwrap();
        let p = pool.first().expect("耦合规范点解可通过");
        let Some(RecoveryMethod::MetricChords(parameters)) = p.observation.method else {
            panic!("预期最后一级规范弦")
        };
        assert!(parameters.metric_coordinates);
        let knots = line_points(&p.repaired.program).unwrap();
        assert_eq!(knots.first(), source.first());
        assert_eq!(knots.last(), source.last());
        assert!(
            knots[1..knots.len() - 1]
                .iter()
                .all(|&v| v == quantize_vec3(v).map(f64::from))
        );
        let baseline = p.observation.reference_fit_m;
        assert!(p.observation.authored_fit_m.unwrap().within(baseline));
        assert!(p.observation.candidate_fit_m.within(baseline));
    }
}
