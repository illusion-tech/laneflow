//! 在一个来源弦的内部选取共享接点与切向，两侧分别拟合后再验证整条内部边。
use super::source_turn::{Frame, SourceDirections, bearing, directions, wrapped};
use super::*;

const PARTITIONS: u64 = 4_096;
const SAMPLING: u64 = 6_000_000;
const DISTANCES: u64 = 5_000_000;

fn heading_step(direction: GeometryDirectionProfile) -> f64 {
    if direction == GeometryDirectionProfile::Compact5Deg {
        4.83
    } else {
        1.88
    }
}

fn balanced(direction: &GeometryDirectionProfile) -> bool {
    *direction == GeometryDirectionProfile::Balanced2Deg
}

fn serialize_step<S: serde::Serializer>(
    direction: &GeometryDirectionProfile,
    output: S,
) -> std::result::Result<S::Ok, S::Error> {
    output.serialize_f64(heading_step(*direction))
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
enum BudgetStop {
    Partitions,
    Sampling,
    SourceFit,
}

type Enumeration<T> = std::result::Result<T, BudgetStop>;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
enum Limit {
    SharedTurnWindow,
    RemainingEdgeBudget,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct Stop {
    resource: BudgetStop,
    limit: Limit,
}

impl Stop {
    fn from_window(resource: BudgetStop, initial: [u64; 3]) -> Self {
        let (available, maximum) = match resource {
            BudgetStop::Partitions => (initial[0], PARTITIONS),
            BudgetStop::Sampling => (initial[1], SAMPLING),
            BudgetStop::SourceFit => (initial[2], DISTANCES),
        };
        Self {
            resource,
            limit: if available < maximum {
                Limit::RemainingEdgeBudget
            } else {
                Limit::SharedTurnWindow
            },
        }
    }

    fn error(self) -> Error {
        let domain = match self.resource {
            BudgetStop::Partitions => "partitions",
            BudgetStop::Sampling => "sampling",
            BudgetStop::SourceFit => "source fit",
        };
        let limit = match self.limit {
            Limit::SharedTurnWindow => "shared-turn window",
            Limit::RemainingEdgeBudget => "remaining edge budget for shared turn",
        };
        Error::SumoModel(format!("budget_stopped: {limit}, {domain}"))
    }
}

/// 只识别本轮局部额度。整边停止或合并了其他停止原因时不得继续。
pub(super) fn local_window_only(error: &Error) -> bool {
    let Error::SumoModel(reason) = error else {
        return false;
    };
    [
        BudgetStop::Partitions,
        BudgetStop::Sampling,
        BudgetStop::SourceFit,
    ]
    .into_iter()
    .any(|resource| {
        let stop = Stop {
            resource,
            limit: Limit::SharedTurnWindow,
        };
        matches!(stop.error(), Error::SumoModel(s) if *reason == s)
    })
}

#[test]
fn other_stops_cannot_resume_as_a_local_window() {
    let local = Stop {
        resource: BudgetStop::Sampling,
        limit: Limit::SharedTurnWindow,
    };
    let edge = Stop {
        limit: Limit::RemainingEdgeBudget,
        ..local
    };
    assert!(local_window_only(&local.error()));
    assert!(!local_window_only(&edge.error()));
    let both = combine_stops(Some(local.error()), Some(edge.error())).unwrap();
    assert!(!local_window_only(&both));
}
#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
enum Half {
    Straight,
    Support {
        #[serde(rename = "endOffsetDegrees")]
        end_offset_degrees: f64,
        #[serde(rename = "minimumChordM")]
        minimum_chord_m: f64,
        #[serde(rename = "sourceDirections")]
        source_directions: SourceDirections,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Parameters {
    source_span: usize,
    span_fraction: f64,
    normal_shift_ratio: f64,
    tangent_offset_degrees: f64,
    halves: [Half; 2],
    #[serde(
        rename = "maxHeadingIncrementDegrees",
        skip_serializing_if = "balanced",
        serialize_with = "serialize_step"
    )]
    direction: GeometryDirectionProfile,
    #[serde(skip_serializing_if = "Option::is_none")]
    budget_stop: Option<Stop>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    deferred_reference_review: bool,
}

struct Ranked<T> {
    points: Vec<Vec3>,
    score: f64,
    method: T,
}

fn fit_score(
    points: &[Vec3],
    source: &[Vec3],
    old: quality::Fit,
    budget: &mut Units,
) -> Enumeration<f64> {
    let f =
        internal_turn::directed(points, source, 2, budget).map_err(|_| BudgetStop::SourceFit)?;
    let r =
        internal_turn::directed(source, points, 6, budget).map_err(|_| BudgetStop::SourceFit)?;
    Ok((f / old.curve_to_source_estimate_m.max(1e-10))
        .max(r / old.source_to_curve_estimate_m.max(1e-10)))
}

fn emits(
    points: &[Vec3],
    headings: [f64; 2],
    budget: &mut Units,
    direction: GeometryDirectionProfile,
) -> Enumeration<bool> {
    budget
        .take(points.len() as u64 * 7)
        .ok_or(BudgetStop::Sampling)?;
    let mut previous = headings[0];
    for (i, pair) in points.windows(2).enumerate() {
        let [a, b] = [pair[0], pair[1]].map(|p| quantize_vec3(p).map(f64::from));
        let chord = sub(b, a);
        let angle = bearing(chord);
        let limit = if i == 0 {
            0.949_f64
        } else {
            direction.max_runtime_direction_jump_degrees() - 0.051
        };
        if norm(chord) <= 0.100001 || wrapped(angle - previous).abs() > limit.to_radians() {
            return Ok(false);
        }
        previous = angle;
    }
    Ok(wrapped(previous - headings[1]).abs() <= 0.949_f64.to_radians())
}

fn half(
    source: &[Vec3],
    headings: [f64; 2],
    outer_end: usize,
    old: quality::Fit,
    budget: &mut SearchBudget,
    direction: GeometryDirectionProfile,
) -> Enumeration<Vec<Ranked<Half>>> {
    let straight = vec![source[0], source[source.len() - 1]];
    let mut shapes = Vec::with_capacity(13);
    if emits(&straight, headings, &mut budget.sampling, direction)? {
        shapes.push((straight, Half::Straight));
    }
    let allowance = old
        .curve_to_source_estimate_m
        .max(old.source_to_curve_estimate_m)
        .max(0.001);
    for offset in [0.0_f64, 0.86, -0.86] {
        let mut ends = headings;
        ends[outer_end] += offset.to_radians();
        let turn = wrapped(ends[1] - ends[0]);
        for anchors in [SourceDirections::None, SourceDirections::All] {
            budget
                .sampling
                .take(3 * source.len() as u64 + u64::from(MAX_PIECES))
                .ok_or(BudgetStop::Sampling)?;
            let Some(angles) = directions(
                source,
                ends[0],
                turn,
                heading_step(direction).to_radians(),
                anchors,
            ) else {
                continue;
            };
            let n = angles.len() as u64;
            budget
                .sampling
                .take(n * (source.len() as u64 + 6))
                .ok_or(BudgetStop::Sampling)?;
            let Some(frame) = Frame::new(source, &angles, turn.signum()) else {
                continue;
            };
            for floor in [0.1013, 0.103] {
                budget.partitions.take(1).ok_or(BudgetStop::Partitions)?;
                budget.sampling.take(90 * n).ok_or(BudgetStop::Sampling)?;
                let Some(points) = frame.polyline(source, floor, allowance) else {
                    continue;
                };
                if emits(&points, headings, &mut budget.sampling, direction)? {
                    shapes.push((
                        points,
                        Half::Support {
                            end_offset_degrees: offset,
                            minimum_chord_m: floor,
                            source_directions: anchors,
                        },
                    ));
                }
            }
        }
    }
    let mut ranked = Vec::with_capacity(shapes.len());
    for (points, method) in shapes {
        let score = fit_score(&points, source, old, &mut budget.fit)?;
        ranked.push(Ranked {
            points,
            score,
            method,
        });
    }
    ranked.sort_by(|a, b| a.score.total_cmp(&b.score));
    ranked.truncate(2);
    Ok(ranked)
}

fn collect(
    source: &[Vec3],
    ends: [f64; 2],
    old: quality::Fit,
    budget: &mut SearchBudget,
    ranked: &mut Vec<Ranked<Parameters>>,
    direction: GeometryDirectionProfile,
) -> Enumeration<()> {
    for (span, pair) in source.windows(2).enumerate() {
        let chord = sub(pair[1], pair[0]);
        let length = norm(chord);
        if length < 0.26 {
            continue;
        }
        let normal = [-chord[2] / length, 0., chord[0] / length];
        for fraction in [0.5, 0.25, 0.75] {
            for shift in [0., 0.4, -0.4] {
                let shared = add(
                    add(pair[0], scale(chord, fraction)),
                    scale(normal, shift * old.curve_to_source_estimate_m),
                );
                let mut left = source[..=span].to_vec();
                left.push(shared);
                let mut right = vec![shared];
                right.extend_from_slice(&source[span + 1..]);
                for offset in [0.0_f64, 3., -3., 7., -7.] {
                    let tangent = bearing(chord) + offset.to_radians();
                    let a = half(&left, [ends[0], tangent], 0, old, budget, direction)?;
                    if a.is_empty() {
                        continue;
                    }
                    let b = half(&right, [tangent, ends[1]], 1, old, budget, direction)?;
                    for x in &a {
                        for y in &b {
                            if x.points.len() + y.points.len() - 2 > MAX_PIECES as usize {
                                continue;
                            }
                            let mut points = x.points.clone();
                            points.extend_from_slice(&y.points[1..]);
                            if !emits(&points, ends, &mut budget.sampling, direction)? {
                                continue;
                            }
                            let score = fit_score(&points, source, old, &mut budget.fit)?;
                            if !score.is_finite() || score > 1.07 {
                                continue;
                            }
                            let index = ranked.partition_point(|c| c.score < score);
                            if index == 4 || ranked.get(index).is_some_and(|c| c.score == score) {
                                continue;
                            }
                            let method = Parameters {
                                source_span: span,
                                span_fraction: fraction,
                                normal_shift_ratio: shift,
                                tangent_offset_degrees: offset,
                                halves: [x.method, y.method],
                                direction,
                                budget_stop: None,
                                deferred_reference_review: false,
                            };
                            ranked.insert(
                                index,
                                Ranked {
                                    points,
                                    score,
                                    method,
                                },
                            );
                            ranked.truncate(4);
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

pub(super) fn search(
    points: &[Vec3],
    clamps: [Option<Vec3>; 2],
    reference_arc: f64,
    old: quality::Fit,
    budget: &mut SearchBudget,
    pool: &mut ProposalPool,
    mut policy: ReviewPolicy<'_>,
) -> Result<Option<Error>> {
    let direction = policy.direction();
    let [Some(entry), Some(exit)] = clamps else {
        return Ok(None);
    };
    if entry[1] != 0. || exit[1] != 0. || points.iter().any(|p| p[1] != points[0][1]) {
        return Ok(None);
    }
    // 三种资源分别从本边剩余额度取窗口。搜索中断时还须完整检验此前构造的形状。
    let initial = [
        PARTITIONS.min(budget.partitions.0),
        SAMPLING.min(budget.sampling.0),
        DISTANCES.min(budget.fit.0),
    ];
    let mut local = SearchBudget {
        partitions: Units(initial[0]),
        sampling: Units(initial[1]),
        fit: Units(initial[2]),
    };
    let mut ranked = Vec::new();
    let stopped = collect(
        points,
        [bearing(entry), bearing(exit)],
        old,
        &mut local,
        &mut ranked,
        direction,
    )
    .err()
    .map(|resource| Stop::from_window(resource, initial));
    budget.partitions.0 -= initial[0] - local.partitions.0;
    budget.sampling.0 -= initial[1] - local.sampling.0;
    budget.fit.0 -= initial[2] - local.fit.0;
    for Ranked {
        points: shape,
        mut method,
        ..
    } in ranked
    {
        let controls = line_controls(&shape);
        let Some(repaired) = attempt_for_profile(
            points[0],
            controls.iter().map(|c| (c, 0., 1.)),
            clamps,
            &mut budget.sampling,
            direction,
        )?
        else {
            continue;
        };
        let fit = budget.fit(&controls, points)?;
        let preferred = fit.within(old);
        method.budget_stop = stopped;
        method.deferred_reference_review = !preferred;
        let proposal = Proposal {
            repaired,
            controls,
            factors: [0.; 2],
            method: Some(RecoveryMethod::SharedTurn(method)),
            kept_knot: None,
            score: fit.score(),
        };
        policy.submit(proposal, preferred, pool, reference_arc);
    }
    Ok(stopped.map(Stop::error))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s_bend(sign: f64) -> ([Vec3; 5], [Option<Vec3>; 2]) {
        let source = [
            [1118.87, -874.41],
            [1117.16, -875.21],
            [1116.17, -876.11],
            [1115.17, -877.02],
            [1113.48, -877.84],
        ]
        .map(|[x, z]| [x, 2., sign * z]);
        let clamps = [
            Some([-0.9330734549838169, 0., sign * -0.3596858735126566]),
            Some([-0.9201294102696483, 0., sign * -0.3916144383916778]),
        ];
        (source, clamps)
    }

    #[test]
    fn mirrored_s_bends_keep_their_endpoints_and_both_source_fits() {
        for sign in [-1., 1.] {
            let (source, clamps) = s_bend(sign);
            assert!(short_candidates(&source, clamps, true).unwrap().is_empty());
            let pool = candidates(&source, clamps).unwrap();
            let c = pool.first().expect("双向转弯应可重建");
            let Some(RecoveryMethod::SharedTurn(p)) = c.observation.method else {
                panic!("来源段共享接点")
            };
            assert!(
                serde_json::to_value(p)
                    .unwrap()
                    .get("maxHeadingIncrementDegrees")
                    .is_none()
            );
            let compact =
                candidates_for_profile(&source, clamps, GeometryDirectionProfile::Compact5Deg)
                    .unwrap();
            assert_eq!(compact.len(), pool.len());
            assert!(
                compact
                    .iter()
                    .zip(&pool)
                    .all(|(a, b)| a.observation == b.observation
                        && line_points(&a.repaired.program) == line_points(&b.repaired.program))
            );
            let path = line_points(&c.repaired.program).unwrap();
            assert_eq!(path.first(), source.first());
            assert_eq!(path.last(), source.last());
            assert!(path.len() <= MAX_PIECES as usize + 1 && path.iter().all(|v| v[1] == 2.));
            let fit = c.observation.reference_fit_m;
            assert!(c.observation.authored_fit_m.unwrap().within(fit));
            assert!(c.observation.candidate_fit_m.within(fit));
            let source_span = sub(source[p.source_span + 1], source[p.source_span]);
            let direction = unit(source_span).unwrap();
            let normal = [-direction[2], 0., direction[0]];
            // 候选的接点属于两侧同一条折线，法向偏移相对于未量化参考曲线的拟合限额。
            let spans = repair_spans(&source).unwrap();
            let reference = spans
                .iter()
                .enumerate()
                .map(|(i, s)| span_curve(i, s, clamps[0], clamps[1], &spans).map(controls))
                .collect::<Result<Vec<_>>>()
                .unwrap();
            let old = quality::fit(&reference, &source, &mut Units(u64::MAX)).unwrap();
            let shared = add(
                add(source[p.source_span], scale(source_span, p.span_fraction)),
                scale(
                    normal,
                    p.normal_shift_ratio * old.curve_to_source_estimate_m,
                ),
            );
            assert!(
                path[1..path.len() - 1]
                    .iter()
                    .any(|&v| norm(sub(v, shared)) < 1e-8)
            );
        }
    }

    #[test]
    fn compact_s_bend_uses_wider_internal_turns_with_fixed_seams() {
        let (long, clamps) = s_bend(1.);
        let source = long.map(|p| add([200., 2., 200.], scale(sub(p, long[0]), 0.25)));
        assert!(candidates(&source, clamps).unwrap_or_default().is_empty());
        let compact =
            candidates_for_profile(&source, clamps, GeometryDirectionProfile::Compact5Deg).unwrap();
        let candidate = compact.first().expect("紧凑档共享接点");
        let Some(RecoveryMethod::SharedTurn(method)) = candidate.observation.method else {
            panic!("应由两段来源方向联合构造")
        };
        assert_eq!(
            serde_json::to_value(method).unwrap()["maxHeadingIncrementDegrees"],
            4.83
        );
        let points = line_points(&candidate.repaired.program).unwrap();
        assert_eq!(
            [points.first(), points.last()],
            [source.first(), source.last()]
        );
        let canonical = points.iter().map(|&p| quantize_vec3(p)).collect::<Vec<_>>();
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
        assert!(peak > 2.0 && peak <= 4.95);
        for (end, clamp) in [dirs.first().unwrap(), dirs.last().unwrap()]
            .into_iter()
            .zip(clamps)
        {
            assert!(angle_rad(*end, clamp.unwrap()).to_degrees() <= END_CLAMP_DEGREES);
        }
        let fit = candidate.observation.reference_fit_m;
        assert!(candidate.observation.authored_fit_m.unwrap().within(fit));
        assert!(candidate.observation.candidate_fit_m.within(fit));
    }

    #[test]
    fn compact_dense_reference_accepts_a_shared_turn_rejected_by_the_sparse_reference() {
        let source = [[0., 2., 0.], [13.4, 2., 1.2], [14.15, 2., 1.54]];
        let clamps = [3.9_f64, 24.3].map(|angle| {
            let (z, x) = angle.to_radians().sin_cos();
            Some([x, 0., z])
        });
        let spans = repair_spans(&source).unwrap();
        let reference = spans
            .iter()
            .enumerate()
            .map(|(i, span)| span_curve(i, span, clamps[0], clamps[1], &spans).map(controls))
            .collect::<Result<Vec<_>>>()
            .unwrap();
        let sparse = quality::fit(&reference, &source, &mut Units(u64::MAX)).unwrap();
        let candidates =
            candidates_for_profile(&source, clamps, GeometryDirectionProfile::Compact5Deg).unwrap();
        let candidate = candidates.first().expect("经稠密参考资格验收的共享接点");
        let Some(RecoveryMethod::SharedTurn(method)) = candidate.observation.method else {
            panic!("shared turn expected")
        };
        assert!(method.deferred_reference_review);
        let path = line_points(&candidate.repaired.program).unwrap();
        assert_eq!([path.first(), path.last()], [source.first(), source.last()]);
        let authored = quality::fit(&line_controls(&path), &source, &mut Units(u64::MAX)).unwrap();
        assert!(!authored.within(sparse));
        let observed = &candidate.observation;
        assert!(
            observed
                .authored_fit_m
                .unwrap()
                .within(observed.reference_fit_m)
        );
        assert!(observed.candidate_fit_m.within(observed.reference_fit_m));
    }

    #[test]
    fn local_exhaustion_identifies_the_resource_and_does_not_authorize_a_shape() {
        let (source, clamps) = s_bend(1.);
        let headings = clamps.map(|d| bearing(d.unwrap()));
        let old = quality::fit(&line_controls(&source), &source, &mut Units(u64::MAX)).unwrap();
        for (partitions, sampling, fit, expected) in [
            (100, 0, 100, BudgetStop::Sampling),
            (0, SAMPLING, DISTANCES, BudgetStop::Partitions),
            (PARTITIONS, SAMPLING, 0, BudgetStop::SourceFit),
        ] {
            let mut budget = SearchBudget {
                partitions: Units(partitions),
                sampling: Units(sampling),
                fit: Units(fit),
            };
            let mut pool = Vec::new();
            assert_eq!(
                collect(
                    &source,
                    headings,
                    old,
                    &mut budget,
                    &mut pool,
                    GeometryDirectionProfile::Balanced2Deg
                )
                .unwrap_err(),
                expected
            );
            assert!(pool.is_empty());
        }
        assert!(
            !emits(
                &[[0.; 3], [0.0999, 0., 0.]],
                [0., 0.],
                &mut Units(100),
                GeometryDirectionProfile::Balanced2Deg
            )
            .unwrap()
        );
    }
}
