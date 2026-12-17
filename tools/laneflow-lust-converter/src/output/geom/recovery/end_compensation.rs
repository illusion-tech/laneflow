//! 两点来源的端弦方向可能偏离直线。用两组反向的弦抵消侧移，
//! 使两端各自接回来源直线，其间保留一条正向弦。
use super::*;
use crate::ModelFault;

const CHORD: f64 = 0.102;
const ROUNDING_WINDOW: u64 = 100_000;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct EndRule {
    step_degrees: f64,
    return_fraction: f64,
    return_steps: usize,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Parameters {
    ends: [Option<EndRule>; 2],
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    adjacent_coordinates: bool,
}

struct End {
    points: Vec<Vec3>,
    run: f64,
    excursion: f64,
    rule: Option<EndRule>,
}

fn ends(
    start: Vec3,
    axis: Vec3,
    clamp: Option<Vec3>,
    available: f64,
    degrees: f64,
    budget: &mut SearchBudget,
) -> Result<Vec<End>> {
    let normal = [-axis[2], 0., axis[0]];
    let delta = clamp.map_or(0., |c| {
        libm::atan2(dot(c, normal), dot(c, axis)).to_degrees()
    });
    if delta.abs() < 0.83 {
        return Ok(vec![End {
            points: vec![start],
            run: 0.,
            excursion: 0.,
            rule: None,
        }]);
    }
    if delta.abs() >= 90. {
        return Ok(vec![]);
    }
    let magnitude = delta.abs() - 0.65;
    let mut best: Vec<End> = Vec::new();
    for step in [degrees - 0.15, degrees * 0.84] {
        let mut positive = Vec::new();
        let mut angle = magnitude;
        while angle > 0.05 {
            budget.sampling.sample(1)?;
            positive.push(angle);
            angle -= step;
        }
        let last = positive[positive.len() - 1];
        let rise: f64 = positive.iter().map(|a| libm::sin(a.to_radians())).sum();
        for fraction in [0.22, 0.40, 0.56, 0.72, 0.87] {
            let first = step * fraction;
            if last + first > degrees - 0.14 {
                continue;
            }
            for count in 1..=positive.len() + 2 {
                let chords = positive.len() + 2 * count - 1;
                if chords >= MAX_PIECES as usize || first + (count - 1) as f64 * step > 89. {
                    break;
                }
                budget.partition()?;
                budget.sampling.sample((8 * chords + 6) as u64)?;
                let returning = (0..count)
                    .chain((0..count - 1).rev())
                    .map(|i| first + i as f64 * step);
                let fall: f64 = returning.clone().map(|a| libm::sin(a.to_radians())).sum();
                // rise * outward == fall * inward。至少一组采用最短设计弦，
                // 限制另一组的长度，以免把局部的端向补偿延伸到来源另一端。
                let outward = CHORD * (fall / rise).max(1.);
                let inward = CHORD * (rise / fall).max(1.);
                if outward.max(inward) > 4. * CHORD {
                    continue;
                }
                let excursion = rise * outward;
                let mut run = 0.;
                let mut lateral = 0.;
                let mut points = vec![start];
                for (angle, length) in positive
                    .iter()
                    .map(|&a| (a, outward))
                    .chain(returning.map(|a| (-a, inward)))
                {
                    let (sin, cos) = libm::sincos(angle.to_radians());
                    run += length * cos;
                    lateral += length * sin * delta.signum();
                    points.push(add(add(start, scale(axis, run)), scale(normal, lateral)));
                }
                if run + CHORD > available {
                    continue;
                }
                *points.last_mut().expect("return chords") = add(start, scale(axis, run));
                let index = best.partition_point(|b| {
                    b.excursion
                        .total_cmp(&excursion)
                        .then(b.run.total_cmp(&run))
                        .is_le()
                });
                if index < 2 {
                    best.insert(
                        index,
                        End {
                            points,
                            run,
                            excursion,
                            rule: Some(EndRule {
                                step_degrees: step,
                                return_fraction: fraction,
                                return_steps: count,
                            }),
                        },
                    );
                    best.truncate(2);
                }
            }
        }
    }
    Ok(best)
}

pub(super) fn search(
    source: &[Vec3],
    clamps: [Option<Vec3>; 2],
    reference_arc: f64,
    original: quality::Fit,
    budget: &mut SearchBudget,
    pool: &mut ProposalPool,
    remaining_transitions: Option<u64>,
) -> Result<()> {
    let &[start, finish] = source else {
        return Ok(());
    };
    if start[1] != finish[1] || clamps.iter().flatten().any(|v| v[1] != 0.) {
        return Ok(());
    }
    let chord = sub(finish, start);
    let Some(axis) = unit(chord) else {
        return Ok(());
    };
    let length = norm(chord);
    let reversed = scale(axis, -1.);
    let exit = clamps[1].map(|v| scale(v, -1.));
    let mut transitions_left = remaining_transitions
        .unwrap_or_default()
        .min(ROUNDING_WINDOW);
    for degrees in [2., 5.] {
        for entry in ends(start, axis, clamps[0], length, degrees, budget)? {
            for end in ends(finish, reversed, exit, length - entry.run, degrees, budget)? {
                let n = entry.points.len() + end.points.len();
                if n - 1 > MAX_PIECES as usize || (entry.rule.is_none() && end.rule.is_none()) {
                    continue;
                }
                budget.sampling.sample((5 * n) as u64)?;
                let points: Vec<_> = entry
                    .points
                    .iter()
                    .chain(end.points.iter().rev())
                    .copied()
                    .collect();
                let points = if let Some(remaining) = remaining_transitions {
                    let [Some(a), Some(b)] = clamps else {
                        continue;
                    };
                    let mut exhausted = false;
                    let Some(rounded) = turn_rounding::closest_compact_path(
                        &points,
                        [a, b],
                        &mut budget.sampling,
                        &mut transitions_left,
                        &mut exhausted,
                    )?
                    else {
                        if exhausted {
                            let limit = if remaining < ROUNDING_WINDOW {
                                "remaining edge budget"
                            } else {
                                "end-compensation window"
                            };
                            return Err(ModelFault::BudgetAdjacentCoordinates.because(format!(
                                "budget_stopped: {limit}, adjacent coordinates"
                            )));
                        }
                        continue;
                    };
                    rounded
                } else {
                    points
                };
                let controls = line_controls(&points);
                let Some(repaired) = attempt_for_profile(
                    start,
                    controls.iter().map(|c| (c, 0., 1.)),
                    clamps,
                    &mut budget.sampling,
                    GeometryDirectionProfile::Compact5Deg,
                )?
                else {
                    continue;
                };
                let fit = budget.fit(&controls, source)?;
                let proposal = Proposal {
                    repaired,
                    method: Some(RecoveryMethod::EndCompensation(Parameters {
                        ends: [entry.rule, end.rule],
                        adjacent_coordinates: remaining_transitions.is_some(),
                    })),
                    controls,
                    kept_knot: None,
                    factors: [0.; 2],
                    score: fit.score(),
                };
                if fit.within(original) {
                    pool.insert(proposal, reference_arc);
                } else {
                    pool.retain_rejected(proposal);
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn heading(degrees: f64) -> Vec3 {
        let (z, x) = libm::sincos(degrees.to_radians());
        [x, 0., z]
    }

    #[test]
    fn two_clamps_rejoin_the_straight_source_under_compact_qualification() {
        for (origin, sign, adjacent) in [
            ([120., 3., 250.], -1., false),
            ([120., 3., 250.], 1., false),
            ([8192.3, 3., 2000.3], 1., true),
        ] {
            let source = [origin, add(origin, [4.51, 0., 0.])];
            let clamps = [Some(heading(sign * 35.8)), Some(heading(sign * 24.1))];
            assert!(candidates(&source, clamps).unwrap_or_default().is_empty());
            let items =
                candidates_for_profile(&source, clamps, GeometryDirectionProfile::Compact5Deg)
                    .unwrap();
            let c = items
                .first()
                .expect("both compensated ends fit the source chord");
            assert!(matches!(
                c.observation.method,
                Some(RecoveryMethod::EndCompensation(p)) if p.adjacent_coordinates == adjacent
            ));
            assert!(
                c.observation
                    .authored_fit_m
                    .unwrap()
                    .within(c.observation.reference_fit_m)
            );
            assert!(
                c.observation
                    .candidate_fit_m
                    .within(c.observation.reference_fit_m)
            );
            let path = line_points(&c.repaired.program).unwrap();
            assert_eq!([path.first(), path.last()], [source.first(), source.last()]);
            assert!(path.iter().all(|p| p[1] == 3.));
            assert!(path.windows(3).all(|w| re::accepts_line_join(
                GeometryDirectionProfile::Compact5Deg,
                sub(w[1], w[0]),
                sub(w[2], w[1]),
            )));
            let canonical = path.iter().copied().map(quantize_vec3).collect::<Vec<_>>();
            assert!(
                canonical
                    .windows(2)
                    .all(|w| quantized_chord_meters(w[0], w[1]) > QUANTIZED_MIN_SEGMENT_METERS)
            );
            let dirs = canonical
                .windows(2)
                .map(|w| unit(sub(w[1].map(f64::from), w[0].map(f64::from))).unwrap())
                .collect::<Vec<_>>();
            let peak = dirs
                .windows(2)
                .map(|w| angle_rad(w[0], w[1]).to_degrees())
                .fold(0.0_f64, f64::max);
            assert!(peak > 2. && peak <= 4.95);
            assert!(angle_rad(dirs[0], clamps[0].unwrap()).to_degrees() <= END_CLAMP_DEGREES);
            assert!(
                angle_rad(*dirs.last().unwrap(), clamps[1].unwrap()).to_degrees()
                    <= END_CLAMP_DEGREES
            );
        }
    }

    #[test]
    fn an_empty_prior_transition_balance_cannot_authorize_adjacent_coordinates() {
        let source = [[0.; 3], [4.51, 0., 0.]];
        let clamps = [Some(heading(35.8)), Some(heading(24.1))];
        let fit = quality::Fit {
            curve_to_source_estimate_m: 0.3,
            source_to_curve_estimate_m: 0.3,
        };
        let mut budget = SearchBudget {
            partitions: Units(32_768),
            sampling: Units(32_000_000),
            fit: Units(32_000_000),
        };
        let mut pool = ProposalPool::default();
        let error =
            search(&source, clamps, 4.51, fit, &mut budget, &mut pool, Some(0)).unwrap_err();
        assert_eq!(
            error.model_fault().map(|(fault, _)| fault),
            Some(crate::ModelFault::BudgetAdjacentCoordinates),
            "{error}"
        );
        assert!(pool.programs.is_empty());
    }

    #[test]
    fn insufficient_run_and_partition_budget_cannot_authorize_an_end() {
        let mut budget = SearchBudget {
            partitions: Units(32_768),
            sampling: Units(32_000_000),
            fit: Units(0),
        };
        let start = [0.; 3];
        let axis = heading(0.);
        assert!(
            ends(start, axis, Some(heading(36.)), 0.2, 5., &mut budget)
                .unwrap()
                .is_empty()
        );
        budget.partitions = Units(0);
        assert!(ends(start, axis, Some(heading(36.)), 4.5, 5., &mut budget).is_err());
    }
}
