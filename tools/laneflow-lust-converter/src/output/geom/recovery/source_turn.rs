//! 以来源弦方向细分固定转向，用各方向的支撑线分配超过最短弦长的位移。
use super::*;
use crate::ModelFault;

const fn end_offsets(limit: f64) -> [[f64; 2]; 8] {
    [
        [limit, -limit],
        [0., 0.],
        [-limit, limit],
        [limit, limit],
        [-limit, -limit],
        [0.50, -0.50],
        [limit, 0.],
        [0., -limit],
    ]
}

pub(super) const END_OFFSETS: [[f64; 2]; 8] = end_offsets(0.90);
pub(super) const HEADING_STEPS: [f64; 3] = [1.94, 1.87, 1.72];
pub(super) const MINIMUM_CHORDS: [f64; 2] = [0.10055, 0.1025];
pub(super) const ANCHORS: [SourceDirections; 3] = [
    SourceDirections::None,
    SourceDirections::Middle,
    SourceDirections::All,
];
const SHORTLIST: usize = 12;
pub(super) const ROUNDING_TRANSITIONS: u64 = 500_000;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum SourceDirections {
    None,
    Middle,
    All,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Parameters {
    end_chord_offsets_degrees: [f64; 2],
    max_heading_increment_degrees: f64,
    source_directions: SourceDirections,
    minimum_chord_m: f64,
    adjacent_coordinates: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    spacing: Option<Spacing>,
}

pub(super) fn bearing(direction: Vec3) -> f64 {
    libm::atan2(direction[2], direction[0])
}

pub(super) fn wrapped(angle: f64) -> f64 {
    libm::atan2(libm::sin(angle), libm::cos(angle))
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
enum Spacing {
    Uniform,
    FromStart,
    FromEnd,
    BothEnds,
}

pub(super) fn directions(
    source: &[Vec3],
    start: f64,
    turn: f64,
    gap: f64,
    anchors: SourceDirections,
) -> Option<Vec<f64>> {
    spaced_directions(source, start, turn, gap, anchors, Spacing::Uniform)
}

fn spaced_directions(
    source: &[Vec3],
    start: f64,
    turn: f64,
    gap: f64,
    anchors: SourceDirections,
    spacing: Spacing,
) -> Option<Vec<f64>> {
    let total = turn.abs();
    if !(0.001..=std::f64::consts::PI - 0.005).contains(&total) {
        return None;
    }
    let sign = turn.signum();
    let mut cuts = Vec::new();
    if !matches!(anchors, SourceDirections::None) {
        for pair in source.windows(2) {
            let angle = sign * wrapped(bearing(sub(pair[1], pair[0])) - start);
            if angle > gap * 0.5 && angle < total - gap * 0.5 {
                cuts.push(angle);
            }
        }
        if matches!(anchors, SourceDirections::Middle) && !cuts.is_empty() {
            let middle = cuts[cuts.len() / 2];
            cuts.clear();
            cuts.push(middle);
        } else {
            cuts.sort_by(f64::total_cmp);
        }
    }
    cuts.push(total);
    let mut low = 0.;
    let mut result = vec![start];
    for high in cuts {
        let n = ((high - low) / gap).ceil() as usize;
        if result.len() + n > MAX_PIECES as usize {
            return None;
        }
        for j in 1..=n {
            // 每个方向区间不足一个角增量的余量可留在末端、首端或中部。
            let progress = match spacing {
                Spacing::Uniform => low + (high - low) * (j as f64 / n as f64),
                _ if j == n => high,
                Spacing::FromStart => low + j as f64 * gap,
                Spacing::BothEnds if j <= n / 2 => low + j as f64 * gap,
                _ => high - (n - j) as f64 * gap,
            };
            result.push(start + sign * progress);
        }
        low = high;
    }
    (result.len() >= 3).then_some(result)
}

struct Support {
    direction: Vec3,
    cosine: f64,
    slope: f64,
    source_intercept: f64,
}

pub(super) struct Frame {
    lines: Vec<Support>,
    displacement: [f64; 2],
}

impl Frame {
    pub(super) fn new(points: &[Vec3], angles: &[f64], sign: f64) -> Option<Self> {
        let mid = (angles[0] + angles.last()?) * 0.5;
        let axis = [libm::cos(mid), 0., libm::sin(mid)];
        let transverse = [-sign * axis[2], 0., sign * axis[0]];
        let points = points
            .iter()
            .map(|&p| {
                let d = sub(p, points[0]);
                [dot(d, axis), dot(d, transverse)]
            })
            .collect::<Vec<_>>();
        let mut lines = Vec::with_capacity(angles.len());
        let mut previous_slope = f64::NEG_INFINITY;
        for &a in angles {
            let direction = [libm::cos(a), 0., libm::sin(a)];
            let cosine = dot(direction, axis);
            let slope = dot(direction, transverse) / cosine;
            if cosine < 0.02 || !slope.is_finite() || slope <= previous_slope {
                return None;
            }
            let source_intercept = points
                .iter()
                .map(|&[x, y]| y - slope * x)
                .fold(f64::INFINITY, f64::min);
            lines.push(Support {
                direction,
                cosine,
                slope,
                source_intercept,
            });
            previous_slope = slope;
        }
        Some(Self {
            lines,
            displacement: *points.last()?,
        })
    }

    pub(super) fn polyline(
        &self,
        source: &[Vec3],
        floor: f64,
        allowance: f64,
    ) -> Option<Vec<Vec3>> {
        let mut base = [0., 0.];
        let mut lower = Vec::with_capacity(self.lines.len());
        for l in &self.lines {
            lower.push(l.source_intercept - (base[1] - l.slope * base[0]));
            let dx = floor * l.cosine;
            base[0] += dx;
            base[1] += dx * l.slope;
        }
        let [x, y] = [
            self.displacement[0] - base[0],
            self.displacement[1] - base[1],
        ];
        let last = self.lines.last()?.slope;
        let end = y - last * x;
        if x < 0. || y - self.lines[0].slope * x < -1e-9 || end > 1e-9 {
            return None;
        }
        let cap = self
            .lines
            .iter()
            .map(|l| (end + (last - l.slope) * x).min(0.))
            .collect::<Vec<_>>();
        let (mut low, mut high) = (0., allowance);
        for _ in 0..6 {
            let eps = 0.5 * (low + high);
            let (_, worst) = self.envelope(&lower, &cap, end, x, eps)?;
            if worst > eps {
                low = eps;
            } else {
                high = eps;
            }
        }
        let (stations, _) = self.envelope(&lower, &cap, end, x, high)?;
        let mut points = vec![source[0]];
        let mut p = source[0];
        for (l, w) in self
            .lines
            .iter()
            .zip(stations.windows(2))
            .take(self.lines.len() - 1)
        {
            let length = floor + (w[1] - w[0]) / l.cosine;
            if !length.is_finite() || length < floor - 1e-7 {
                return None;
            }
            p = add(p, scale(l.direction, length));
            points.push(p);
        }
        points.push(*source.last()?);
        Some(points)
    }

    // 斜率严格递增。截距的凹上包络给出有序交点，因此延伸量为非负值。
    fn envelope(
        &self,
        lower: &[f64],
        cap: &[f64],
        end: f64,
        x: f64,
        allowance: f64,
    ) -> Option<(Vec<f64>, f64)> {
        let n = self.lines.len();
        let mut b = self
            .lines
            .iter()
            .enumerate()
            .map(|(j, l)| cap[j].min(lower[j] - allowance / l.cosine))
            .collect::<Vec<_>>();
        b[0] = 0.;
        b[n - 1] = end;
        let slope = |j: usize| self.lines[j].slope;
        let mut hull = Vec::with_capacity(n);
        for j in 0..n {
            while let [.., a, z] = hull.as_slice() {
                if (b[*z] - b[*a]) * (slope(j) - slope(*z))
                    > (b[j] - b[*z]) * (slope(*z) - slope(*a))
                {
                    break;
                }
                hull.pop();
            }
            hull.push(j);
        }
        let mut stations = vec![0.; n + 1];
        stations[n] = x;
        let mut worst = 0.0_f64;
        for edge in hull.windows(2) {
            let (l, r) = (edge[0], edge[1]);
            let at = (b[l] - b[r]) / (slope(r) - slope(l));
            if !at.is_finite() {
                return None;
            }
            for j in l + 1..=r {
                stations[j] = at;
                let intercept = b[l] - at * (slope(j) - slope(l));
                worst = worst.max((intercept - lower[j]) * self.lines[j].cosine);
            }
        }
        Some((stations, worst))
    }
}

pub(super) struct Ranked {
    score: f64,
    pub(super) points: Vec<Vec3>,
    pub(super) parameters: Parameters,
}

fn shortlist(
    source: &[Vec3],
    entry: Vec3,
    exit: Vec3,
    old: quality::Fit,
    budget: &mut SearchBudget,
    compact: bool,
    tight: bool,
) -> Result<Vec<Ranked>> {
    let start = bearing(entry);
    let turn = wrapped(bearing(exit) - start);
    let sign = turn.signum();
    let allowance = old
        .curve_to_source_estimate_m
        .max(old.source_to_curve_estimate_m)
        .max(0.001);
    let steps: &[f64] = if tight {
        &[4.935, 4.86]
    } else if compact {
        &[4.91, 4.82]
    } else {
        &HEADING_STEPS
    };
    let minimums = if compact {
        &MINIMUM_CHORDS[..1]
    } else {
        &MINIMUM_CHORDS[..]
    };
    let spacings: &[_] = if compact {
        &[Spacing::FromStart, Spacing::FromEnd, Spacing::BothEnds]
    } else {
        &[Spacing::Uniform]
    };
    let mut ranked = Vec::<Ranked>::new();
    let offsets = if tight {
        end_offsets(0.925)
    } else {
        END_OFFSETS
    };
    for offsets in offsets {
        let [a, b] = offsets.map(|degrees| sign * degrees.to_radians());
        let adjusted = wrapped(turn + b - a);
        if adjusted * turn <= 0. {
            continue;
        }
        for (spacing, gap) in spacings
            .iter()
            .flat_map(|&s| steps.iter().map(move |&g| (s, g)))
        {
            for anchors in ANCHORS {
                budget
                    .sampling
                    .sample(3 * source.len() as u64 + MAX_PIECES as u64)?;
                let Some(angles) = spaced_directions(
                    source,
                    start + a,
                    adjusted,
                    gap.to_radians(),
                    anchors,
                    spacing,
                ) else {
                    continue;
                };
                let n = angles.len() as u64;
                budget.sampling.sample(n * (source.len() as u64 + 6))?;
                let Some(frame) = Frame::new(source, &angles, sign) else {
                    continue;
                };
                for &floor in minimums {
                    budget.partition()?;
                    // 七次上包络，每次建立截距、扫描凸壳与各交点。每个索引最多进出壳一次。
                    budget.sampling.sample(90 * n)?;
                    let Some(points) = frame.polyline(source, floor, allowance) else {
                        continue;
                    };
                    let score = coarse_fit_ratio(&points, source, old, &mut budget.fit)?;
                    if !score.is_finite() || score > 1.13 {
                        continue;
                    }
                    let index = ranked.partition_point(|p| p.score < score);
                    if index == SHORTLIST || ranked.get(index).is_some_and(|p| p.score == score) {
                        continue;
                    }
                    let parameters = Parameters {
                        end_chord_offsets_degrees: offsets.map(|degrees| sign * degrees),
                        max_heading_increment_degrees: gap,
                        source_directions: anchors,
                        minimum_chord_m: floor,
                        adjacent_coordinates: false,
                        spacing: compact.then_some(spacing),
                    };
                    ranked.insert(
                        index,
                        Ranked {
                            score,
                            points,
                            parameters,
                        },
                    );
                    ranked.truncate(SHORTLIST);
                }
            }
        }
    }
    Ok(ranked)
}

pub(super) fn coarse_fit_ratio(
    points: &[Vec3],
    source: &[Vec3],
    reference: quality::Fit,
    budget: &mut Units,
) -> Result<f64> {
    let forward = internal_turn::directed(points, source, 2, budget)?;
    let reverse = internal_turn::directed(source, points, 6, budget)?;
    Ok((forward / reference.curve_to_source_estimate_m.max(1e-10))
        .max(reverse / reference.source_to_curve_estimate_m.max(1e-10)))
}

pub(super) struct Rounding<'a> {
    pub(super) direction: GeometryDirectionProfile,
    /// 顶点预筛腾出名额后才用更靠近方向上限的格点。
    pub(super) tight: bool,
    pub(super) transitions_left: &'a mut u64,
}

pub(super) fn search(
    points: &[Vec3],
    clamps: [Option<Vec3>; 2],
    reference_arc: f64,
    old: quality::Fit,
    budget: &mut SearchBudget,
    pool: &mut ProposalPool,
    rounding: Rounding<'_>,
) -> Result<Vec<Ranked>> {
    let Rounding {
        direction,
        tight,
        transitions_left,
    } = rounding;
    let compact = direction == GeometryDirectionProfile::Compact5Deg;
    let [Some(entry), Some(exit)] = clamps else {
        return Ok(Vec::new());
    };
    if entry[1] != 0. || exit[1] != 0. || points.iter().any(|p| p[1] != points[0][1]) {
        return Ok(Vec::new());
    }
    let mut emitted = 0;
    let ranked = shortlist(points, entry, exit, old, budget, compact, tight)?;
    for item in &ranked {
        let raw = &item.points;
        let mut parameters = item.parameters;
        let mut controls = line_controls(raw);
        let emit = |controls: &[Control], sampling: &mut Units| {
            attempt_for_profile(
                raw[0],
                controls.iter().map(|c| (c, 0., 1.)),
                clamps,
                sampling,
                direction,
            )
        };
        let repaired = if let Some(repaired) = emit(&controls, &mut budget.sampling)? {
            repaired
        } else {
            let rounded = if compact {
                let mut stopped = false;
                let path = turn_rounding::closest_compact_path(
                    raw,
                    [entry, exit],
                    &mut budget.sampling,
                    transitions_left,
                    &mut stopped,
                )?;
                if stopped {
                    return Err(ModelFault::BudgetAdjacentCoordinates
                        .because("budget_stopped: remaining edge budget, adjacent coordinates"));
                }
                path
            } else {
                turn_rounding::closest_path(
                    raw,
                    [entry, exit],
                    &mut budget.sampling,
                    transitions_left,
                )?
            };
            let Some(rounded) = rounded else {
                continue;
            };
            controls = line_controls(&rounded);
            let Some(repaired) = emit(&controls, &mut budget.sampling)? else {
                continue;
            };
            parameters.adjacent_coordinates = true;
            repaired
        };
        let fit = budget.fit(&controls, points)?;
        if fit.within(old) || compact {
            if compact {
                budget
                    .sampling
                    .sample((5 * (controls.len() + 1) + 8) as u64)?;
            }
            pool.insert(
                Proposal {
                    repaired,
                    controls,
                    factors: [0.; 2],
                    method: Some(RecoveryMethod::SourceTurn(parameters)),
                    kept_knot: None,
                    score: fit.score(),
                },
                reference_arc,
            );
        }
        emitted += 1;
        if emitted == 4 {
            break;
        }
    }
    Ok(ranked)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outlying_heading_vertices_leave_room_for_a_strict_source_turn() {
        let source = [
            [0.; 3],
            [-0.77, 0., -2.74],
            [-0.48, 0., -5.07],
            [-0.42, 0., -5.16],
        ];
        let clamps = [
            Some([-0.37266, 0., -0.92797]),
            Some([0.56912, 0., -0.82226]),
        ];
        let candidates =
            candidates_for_profile(&source, clamps, GeometryDirectionProfile::Compact5Deg).unwrap();
        assert!(!candidates.is_empty());
        for candidate in candidates {
            let o = candidate.observation;
            assert!(matches!(o.method, Some(RecoveryMethod::SourceTurn(_))));
            assert!(o.candidate_fit_m.within(o.reference_fit_m));
            assert!(o.authored_fit_m.unwrap().within(o.reference_fit_m));
        }
    }

    #[test]
    fn compact_nonuniform_grid_keeps_welds_and_passes_both_dense_fits() {
        let points = [[0., 1., 0.], [1.6, 1., 1.27], [1.98, 1., 2.27]];
        let clamps = [20.2_f64, 68.9].map(|t| {
            let (z, x) = libm::sincos(t.to_radians());
            Some([x, 0., z])
        });
        let compact = GeometryDirectionProfile::Compact5Deg;
        let choices = candidates_for_profile(&points, clamps, compact).unwrap();
        let first = choices.first().expect("从端向开始分配角增量");
        let Some(RecoveryMethod::SourceTurn(params)) = first.observation.method else {
            panic!("expected source direction grid")
        };
        assert_eq!(params.spacing, Some(Spacing::FromStart));
        let path = line_points(&first.repaired.program).unwrap();
        assert_eq!([path.first(), path.last()], [points.first(), points.last()]);
        assert!(path.windows(3).all(|w| re::accepts_line_join(
            compact,
            sub(w[1], w[0]),
            sub(w[2], w[1])
        )));
        let obs = &first.observation;
        assert!(obs.authored_fit_m.unwrap().within(obs.reference_fit_m));
        assert!(obs.candidate_fit_m.within(obs.reference_fit_m));
    }

    #[test]
    fn a_source_turn_preserves_both_endpoints_and_source_fit_in_both_directions() {
        for sign in [-1., 1.] {
            let points = [[-3420.9, 632.17], [-3419.21, 631.42], [-3417.74, 631.47]]
                .map(|[x, z]| [x, 3., sign * z]);
            let clamps = [
                Some([0.7777646539643557, 0., sign * -0.628555600598472]),
                Some([0.9994288125510109, 0., sign * 0.03379421019754887]),
            ];
            // 这条短弯现在不必靠本方法恢复；这里只核对本方法给出的候选本身。
            let candidates = candidates(&points, clamps).unwrap();
            let c = candidates.first().expect("可按来源方向构造的短弯");
            assert!(matches!(
                c.observation.method,
                Some(RecoveryMethod::SourceTurn(_))
            ));
            let p = line_points(&c.repaired.program).unwrap();
            assert_eq!(p.first(), points.first());
            assert_eq!(p.last(), points.last());
            assert!(p.iter().all(|q| q[1] == 3.));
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
        }
    }

    #[test]
    fn duplicate_slopes_and_unreachable_fixed_endpoints_are_rejected() {
        let points = [[0.; 3], [0.05, 0., 0.05]];
        assert!(Frame::new(&points, &[0., 0.25, 0.25, 0.5], 1.).is_none());
        let frame = Frame::new(&points, &[0., 0.25, 0.5], 1.).unwrap();
        assert!(frame.polyline(&points, 0.101, 0.01).is_none());
        assert!(
            directions(
                &points,
                0.,
                std::f64::consts::PI,
                0.03,
                SourceDirections::None
            )
            .is_none()
        );
    }

    #[test]
    fn sampling_or_partition_exhaustion_stops_before_ranking() {
        let points = [[0.; 3], [1., 0., 1.]];
        let entry = [1., 0., 0.];
        let exit = [0.5, 0., 0.86602540378];
        let mut fit_budget = Units(32_000_000);
        let old = quality::fit(&line_controls(&points), &points, &mut fit_budget).unwrap();
        for (partitions, sampling) in [(1000, 0), (0, 32_000_000)] {
            let mut budget = SearchBudget {
                partitions: Units(partitions),
                sampling: Units(sampling),
                fit: Units(32_000_000),
            };
            assert!(shortlist(&points, entry, exit, old, &mut budget, false, false).is_err());
        }
    }
}
