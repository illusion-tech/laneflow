//! 按来源方向分配长度，固定端点并保留每条规范弦的最短长度。
use super::chord_lengths::{self, Chord, axis};
use super::source_turn::{bearing, wrapped};
use super::*;
use crate::ModelFault;

const RANKED: usize = 12;
const REFIT_STEPS: u8 = 6;
const MIN_LENGTHS: [f64; 2] = [0.1016, 0.1048];
const ANGLE_STEPS: [f64; 2] = [1.73, 1.52];

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
enum Directions {
    Source,
    EndpointSweep,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
enum Resource {
    Partitions,
    Sampling,
    SourceFit,
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Parameters {
    directions: Directions,
    step_degrees: f64,
    minimum_chord_m: f64,
    clamp_allowance_degrees: f64,
    intermediate_weight: f64,
    refit_steps: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    search_window_stopped: Option<Resource>,
}

struct Ranked {
    points: Vec<Vec3>,
    score: f64,
    parameters: Parameters,
}

struct Window<'a> {
    edge: &'a mut SearchBudget,
    remaining: [u64; 3],
    stopped: Option<Resource>,
}

impl<'a> Window<'a> {
    fn new(edge: &'a mut SearchBudget) -> Self {
        // 留出正式发射和双向拟合所用的整边余额。
        let remaining = [
            edge.partitions.0.min(1_024),
            (edge.sampling.0 * 3 / 4).min(4_000_000),
            (edge.fit.0 / 2).min(3_000_000),
        ];
        Self {
            edge,
            remaining,
            stopped: None,
        }
    }

    fn charge(&mut self, resource: Resource, units: usize) -> Option<()> {
        let (index, edge) = match resource {
            Resource::Partitions => (0, &mut self.edge.partitions),
            Resource::Sampling => (1, &mut self.edge.sampling),
            Resource::SourceFit => (2, &mut self.edge.fit),
        };
        let Some(next) = self.remaining[index].checked_sub(units as u64) else {
            self.stopped = Some(resource);
            return None;
        };
        self.remaining[index] = next;
        edge.take(units as u64)
    }
}

fn chords(
    source: &[Vec3],
    clamps: [Option<Vec3>; 2],
    p: Parameters,
    window: &mut Window<'_>,
) -> Option<Option<Vec<Chord>>> {
    window.charge(Resource::Sampling, 4 * source.len())?;
    let mut spans: Vec<_> = source
        .windows(2)
        .map(|s| {
            let span = sub(s[1], s[0]);
            (bearing(span), norm(span))
        })
        .collect();
    let limit = p.clamp_allowance_degrees.to_radians();
    let endpoint = |angle, clamp: Option<Vec3>| {
        clamp.map_or(angle, |dir| {
            let heading = bearing(dir);
            heading + wrapped(angle - heading).clamp(-limit, limit)
        })
    };
    let start = endpoint(spans[0].0, clamps[0]);
    let finish = endpoint(spans.last()?.0, clamps[1]);
    let step = p.step_degrees.to_radians();
    if p.directions == Directions::Source {
        return chord_lengths::mesh(
            start,
            spans.into_iter().chain([(finish, 0.)]),
            step,
            p.minimum_chord_m,
            MAX_PIECES as usize,
            |n| window.charge(Resource::Sampling, n),
        );
    }
    // 展开角度，要求每条来源方向都位于端向给定的转向区间（允许一个角步的偏离）。
    let mut previous = start;
    for (heading, _) in &mut spans {
        *heading = previous + wrapped(*heading - previous);
        previous = *heading;
    }
    let turn = previous + wrapped(finish - previous) - start;
    let pieces = (turn.abs() / step).ceil() as usize;
    if turn.abs() < step
        || pieces >= MAX_PIECES as usize
        || spans.iter().any(|(angle, _)| {
            (angle - start) * turn < -step * turn.abs()
                || (angle - start - turn) * turn > step * turn.abs()
        })
    {
        return Some(None);
    }
    window.charge(Resource::Sampling, (2 * spans.len() + 1) * (pieces + 1))?;
    let mut chords: Vec<_> = (0..=pieces)
        .map(|i| Chord {
            axis: axis(start + turn * i as f64 / pieces as f64),
            target_length: 0.,
            source_bearing: true,
        })
        .collect();
    // 将每段长度按与各弦方向的角距分布，避免在一个角格中放置整段长度。
    for (heading, length) in spans {
        let center = ((heading - start) / turn * pieces as f64).clamp(0., pieces as f64);
        let weight = |i: usize| {
            let offset = center - i as f64;
            libm::exp(-0.07 * (offset * offset))
        };
        let total: f64 = (0..=pieces).map(weight).sum();
        for (i, chord) in chords.iter_mut().enumerate() {
            chord.target_length += length * weight(i) / total;
        }
    }
    Some(Some(chords))
}

fn path(
    source: &[Vec3],
    chords: &[Chord],
    lengths: &[f64],
    window: &mut Window<'_>,
) -> Option<Vec<Vec3>> {
    window.charge(Resource::Sampling, chords.len() + 1)?;
    let mut current = source[0];
    let mut points = vec![current];
    for (chord, length) in chords.iter().zip(lengths).take(chords.len() - 1) {
        current = add(current, scale(chord.axis, *length));
        points.push(current);
    }
    points.push(source[source.len() - 1]);
    Some(points)
}

fn closest(point: Vec3, line: &[Vec3]) -> (Vec3, usize, f64) {
    let mut nearest = (f64::INFINITY, [0.; 3], 0, 0.);
    for (i, pair) in line.windows(2).enumerate() {
        let span = sub(pair[1], pair[0]);
        let fraction = (dot(sub(point, pair[0]), span) / dot(span, span)).clamp(0., 1.);
        let difference = sub(point, add(pair[0], scale(span, fraction)));
        let squared = dot(difference, difference);
        if squared < nearest.0 {
            nearest = (squared, difference, i, fraction);
        }
    }
    (nearest.1, nearest.2, nearest.3)
}

// 预排序用的稀疏残差及各顶点的改进方向。正式审核仍经质量模块。
fn score(
    points: &[Vec3],
    source: &[Vec3],
    fit: quality::Fit,
    window: &mut Window<'_>,
) -> Option<(f64, Vec<Vec3>)> {
    window.charge(Resource::SourceFit, 6 * points.len() * (source.len() - 1))?;
    let mut gradient = vec![[0.; 3]; points.len()];
    let mut peak = 0.0_f64;
    let forward = fit.curve_to_source_estimate_m.max(1e-5);
    let reverse = fit.source_to_curve_estimate_m.max(1e-5);
    for i in 1..points.len() - 1 {
        let (delta, _, _) = closest(points[i], source);
        let cost = dot(delta, delta).sqrt() / forward;
        peak = peak.max(cost);
        gradient[i] = scale(delta, cost * cost / forward.max(0.001));
    }
    for pair in source.windows(2) {
        for k in 0..4 {
            let point = add(pair[0], scale(sub(pair[1], pair[0]), k as f64 / 4.));
            let (delta, i, t) = closest(point, points);
            let cost = dot(delta, delta).sqrt() / reverse;
            peak = peak.max(cost);
            let pull = scale(delta, -cost * cost / reverse.max(0.001));
            gradient[i] = add(gradient[i], scale(pull, 1. - t));
            gradient[i + 1] = add(gradient[i + 1], scale(pull, t));
        }
    }
    Some((peak, gradient))
}

fn canonical_chords(points: &[Vec3], clamps: [Option<Vec3>; 2]) -> bool {
    let mut previous = clamps[0];
    for (i, pair) in points.windows(2).enumerate() {
        let [a, b] = [pair[0], pair[1]].map(|p| quantize_vec3(p).map(f64::from));
        let chord = sub(b, a);
        if norm(chord) <= 0.10003 {
            return false;
        }
        let Some(next) = unit(chord) else {
            return false;
        };
        let limit = if i == 0 { 0.949 } else { 1.947 };
        if previous.is_some_and(|v| angle_rad(v, next).to_degrees() > limit) {
            return false;
        }
        previous = Some(next);
    }
    previous
        .zip(clamps[1])
        .is_none_or(|(a, b)| angle_rad(a, b).to_degrees() <= 0.949)
}

struct Search<'a> {
    source: &'a [Vec3],
    clamps: [Option<Vec3>; 2],
    displacement: Vec3,
    fit: quality::Fit,
    best: Vec<Ranked>,
}

impl Search<'_> {
    fn retain(
        &mut self,
        points: Vec<Vec3>,
        score: f64,
        parameters: Parameters,
        window: &mut Window<'_>,
    ) -> Option<()> {
        if !score.is_finite()
            || score >= 1.13
            || self.best.len() == RANKED && score >= self.best.last()?.score
        {
            return Some(());
        }
        for item in &self.best {
            if item.points.len() == points.len() {
                // 比较前预扣这两条点列的完整长度，包含相等点列全部读完的情形。
                window.charge(Resource::Sampling, points.len())?;
                if item.points == points {
                    return Some(());
                }
            }
        }
        window.charge(Resource::Sampling, points.len())?;
        if canonical_chords(&points, self.clamps) {
            let index = self.best.partition_point(|item| item.score <= score);
            self.best.insert(
                index,
                Ranked {
                    points,
                    score,
                    parameters,
                },
            );
            self.best.truncate(RANKED);
        }
        Some(())
    }

    fn refine(
        &mut self,
        chords: &[Chord],
        mut lengths: Vec<f64>,
        mut p: Parameters,
        window: &mut Window<'_>,
    ) -> Option<()> {
        for iteration in 0..=REFIT_STEPS {
            let points = path(self.source, chords, &lengths, window)?;
            let (before, gradient) = score(&points, self.source, self.fit, window)?;
            p.refit_steps = iteration;
            self.retain(points, before, p, window)?;
            if iteration == REFIT_STEPS || before < 0.7 {
                break;
            }
            window.charge(Resource::Sampling, 2 * chords.len())?;
            let mut right = [0.; 3];
            let mut direction = vec![0.; chords.len()];
            for i in (0..chords.len()).rev() {
                right = add(right, gradient[i + 1]);
                direction[i] = dot(right, chords[i].axis);
            }
            let largest = direction.iter().map(|d| d.abs()).fold(0., f64::max);
            if largest < 1e-12 {
                break;
            }
            let mut rate = self.fit.curve_to_source_estimate_m.clamp(0.002, 0.25) * 0.8 / largest;
            let mut improved = false;
            for _ in 0..6 {
                window.charge(Resource::Sampling, chords.len())?;
                let target: Vec<_> = chords
                    .iter()
                    .zip(&lengths)
                    .zip(&direction)
                    .map(|((&c, &l), &d)| Chord {
                        target_length: l - d * rate,
                        ..c
                    })
                    .collect();
                if let Some(next) = chord_lengths::project(
                    &target,
                    p.minimum_chord_m,
                    1.,
                    self.displacement,
                    chord_lengths::ITERATIONS,
                    &mut |n| window.charge(Resource::Sampling, 2 * n + 8),
                )? {
                    let (after, _) = score(
                        &path(self.source, chords, &next, window)?,
                        self.source,
                        self.fit,
                        window,
                    )?;
                    if after < before * (1. - 1e-6) {
                        lengths = next;
                        improved = true;
                        break;
                    }
                }
                rate *= 0.32;
            }
            if !improved {
                break;
            }
        }
        Some(())
    }

    fn enumerate(&mut self, window: &mut Window<'_>) -> Option<()> {
        for minimum_chord_m in MIN_LENGTHS {
            for step_degrees in ANGLE_STEPS {
                for directions in [Directions::Source, Directions::EndpointSweep] {
                    for clamp_allowance_degrees in [0., 0.8] {
                        window.charge(Resource::Partitions, 1)?;
                        let mut p = Parameters {
                            directions,
                            step_degrees,
                            minimum_chord_m,
                            clamp_allowance_degrees,
                            intermediate_weight: 1.,
                            refit_steps: 0,
                            search_window_stopped: None,
                        };
                        let Some(chords) = chords(self.source, self.clamps, p, window)? else {
                            continue;
                        };
                        // 扫掠格内每条弦都分到来源长度，权值相同，只求一次。
                        let weights: &[f64] = match directions {
                            Directions::Source => &[0.08, 1.],
                            Directions::EndpointSweep => &[1.],
                        };
                        for &weight in weights {
                            p.intermediate_weight = weight;
                            if let Some(lengths) = chord_lengths::project(
                                &chords,
                                minimum_chord_m,
                                weight,
                                self.displacement,
                                chord_lengths::ITERATIONS,
                                &mut |n| window.charge(Resource::Sampling, 2 * n + 8),
                            )? {
                                self.refine(&chords, lengths, p, window)?;
                            }
                        }
                    }
                }
            }
        }
        Some(())
    }
}

pub(super) fn search(
    source: &[Vec3],
    clamps: [Option<Vec3>; 2],
    reference_arc: f64,
    old: quality::Fit,
    budget: &mut SearchBudget,
    pool: &mut ProposalPool,
) -> Result<Option<Error>> {
    if !source.iter().all(|p| p[1] == source[0][1])
        || !clamps.iter().flatten().all(|c| c[1].abs() < 1e-12)
    {
        return Ok(None);
    }
    let mut search = Search {
        source,
        clamps,
        displacement: sub(source[source.len() - 1], source[0]),
        fit: old,
        best: Vec::new(),
    };
    let stopped = {
        let mut window = Window::new(budget);
        search.enumerate(&mut window);
        window.stopped
    };
    for item in search.best {
        let controls = line_controls(&item.points);
        let repaired = match attempt(
            source[0],
            controls.iter().map(|c| (c, 0., 1.)),
            clamps,
            &mut budget.sampling,
        ) {
            Ok(Some(repaired)) => repaired,
            Ok(None) => continue,
            Err(stopped) => return Ok(Some(stopped)),
        };
        let Some(fit) = quality::fit(&controls, source, &mut budget.fit) else {
            return Ok(Some(
                ModelFault::BudgetInternalAllocation
                    .because("budget_stopped: internal allocation final source fit"),
            ));
        };
        if fit.within(old) {
            let parameters = Parameters {
                search_window_stopped: stopped,
                ..item.parameters
            };
            pool.insert(
                Proposal {
                    repaired,
                    controls,
                    factors: [0.; 2],
                    method: Some(RecoveryMethod::InternalAllocation(parameters)),
                    kept_knot: None,
                    score: fit.score(),
                },
                reference_arc,
            );
        }
    }
    Ok(stopped.map(|r| {
        let domain = match r {
            Resource::Partitions => "partitions",
            Resource::Sampling => "sampling",
            Resource::SourceFit => "source fit",
        };
        ModelFault::BudgetInternalAllocation.because(format!(
            "budget_stopped: internal allocation search window ({domain})"
        ))
    }))
}

#[cfg(test)]
mod tests;
