//! 按首末切向构造相切双圆弧的三次近似。粗网格只参与排序，资格仍由完整拟合决定。

use super::*;
use crate::ModelFault;
use std::f64::consts::{FRAC_1_SQRT_2, SQRT_2};

mod refined;

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Parameters {
    lead_fractions: [f64; 2],
    tangent_ratio: f64,
}

/// 圆弧起点切向绕端点连线反射即为终点切向。每个控制柄长为
/// 2·弦长 / (3·(1 + cos(半圆心角)))，适用于圆心角趋于零的直段。
fn arc(start: Vec3, tangent: Vec3, end: Vec3) -> Option<(Control, f64)> {
    let delta = sub(end, start);
    let axis = unit(delta)?;
    let cosine = dot(tangent, axis);
    let length = norm(delta);
    if cosine < 0.45 || length <= f64::from(QUANTIZED_MIN_SEGMENT_METERS) {
        return None;
    }
    let finish = unit(sub(scale(axis, 2.0 * cosine), tangent))?;
    let handle = (2.0 / 3.0) * length / (1.0 + cosine);
    Some((
        [
            start,
            add(start, scale(tangent, handle)),
            sub(end, scale(finish, handle)),
            end,
            tangent,
            finish,
        ],
        2.0 / (1.0 + cosine),
    ))
}

struct Shape {
    curves: Vec<Control>,
    parameters: Parameters,
    handle_factors: [f64; 2],
}

fn tangent_scan(c: &Control, sampling: &mut Units) -> Result<Option<Vec<f64>>> {
    sampling.sample((SCAN_STEPS + 1) as u64)?;
    Ok(scan(&BezierSpan {
        a: c[0],
        c1: c[1],
        c2: c[2],
        b: c[3],
        dir_a: c[4],
        dir_b: c[5],
    })
    .0)
}
impl Shape {
    fn new(first: &Control, last: &Control, parameters: Parameters) -> Option<Self> {
        let (start, end) = (first[0], last[3]);
        let (entry, exit) = (first[4], last[5]);
        let span = norm(sub(end, start));
        let [lead, tail] = parameters.lead_fractions.map(|f| f * span);
        if [lead, tail]
            .into_iter()
            .any(|v| v > 0.0 && v < SAMPLE_MIN_CHORD_METERS)
        {
            return None;
        }
        let p = add(start, scale(entry, lead));
        let q = sub(end, scale(exit, tail));
        let delta = sub(q, p);
        let ratio = parameters.tangent_ratio;
        // 首末切向距离为 d 和 ratio*d。用二次方程的有理化正根求两弧接点。
        let quadratic = 2.0 * ratio * (1.0 - dot(entry, exit)).max(0.0);
        let linear = dot(delta, add(entry, scale(exit, ratio)));
        let squared_span = dot(delta, delta);
        let denominator = linear + (linear * linear + quadratic * squared_span).sqrt();
        if denominator <= 1e-9 {
            return None;
        }
        let distance = squared_span / denominator;
        let join = add(
            p,
            scale(
                add(delta, scale(sub(entry, exit), ratio * distance)),
                1.0 / (1.0 + ratio),
            ),
        );
        let (left, left_factor) = arc(p, entry, join)?;
        let (reverse, right_factor) = arc(q, scale(exit, -1.0), join)?;
        let right = [
            reverse[3],
            reverse[2],
            reverse[1],
            reverse[0],
            scale(reverse[5], -1.0),
            exit,
        ];
        if dot(left[5], right[4]) < 1.0 - 1e-8 {
            return None;
        }
        let mut curves = Vec::with_capacity(4);
        if lead > 0.0 {
            curves.push(controls(SpanCurve::Line(start, p, entry)));
        }
        curves.extend([left, right]);
        if tail > 0.0 {
            curves.push(controls(SpanCurve::Line(q, end, exit)));
        }
        Some(Self {
            curves,
            parameters,
            handle_factors: [left_factor, right_factor],
        })
    }

    fn rank(&self, source: &[Vec3], budget: &mut SearchBudget) -> Result<f64> {
        let samples = 8 * self.curves.len() + 1;
        budget.sampling.sample(samples as u64)?;
        let distances = samples * (source.len() - 1) + source.len() * (samples - 1);
        budget
            .fit
            .take(distances as u64)
            .ok_or_else(|| ModelFault::BudgetSourceFit.because("budget_stopped: source fit"))?;
        let mut grid = Vec::with_capacity(samples);
        for curve in &self.curves {
            grid.extend((0..8).map(|k| point(curve, f64::from(k) / 8.0)));
        }
        grid.push(self.curves.last().expect("two arc spans")[3]);
        let nearest = |p, line: &[Vec3]| {
            line.windows(2)
                .map(|ends| distance_to_chord(p, ends[0], ends[1]))
                .fold(f64::INFINITY, f64::min)
        };
        Ok(grid
            .iter()
            .map(|&p| nearest(p, source))
            .chain(source.iter().map(|&p| nearest(p, &grid)))
            .fold(0.0, f64::max))
    }

    fn emit(
        &self,
        clamps: [Option<Vec3>; 2],
        budget: &mut SearchBudget,
    ) -> Result<Option<RepairedCurve>> {
        let tables = self
            .curves
            .iter()
            .map(|c| tangent_scan(c, &mut budget.sampling))
            .collect::<Result<Vec<_>>>()?;
        for degrees in [1.89, 1.80, 1.93, 1.65, 1.50] {
            budget.partition()?;
            let counts: Vec<_> = tables
                .iter()
                .map(|table| {
                    table
                        .as_ref()
                        .map_or(1, |t| (t[SCAN_STEPS].to_degrees() / degrees).ceil() as u32)
                        .max(1)
                })
                .collect();
            if counts.iter().map(|&n| u64::from(n)).sum::<u64>() > u64::from(MAX_PIECES) {
                continue;
            }
            let steps: Vec<_> = tables
                .iter()
                .zip(counts)
                .map(|(t, n)| {
                    t.as_ref()
                        .map_or_else(|| vec![0.0, 1.0], |t| split_params(t, n))
                })
                .collect();
            let chords = self
                .curves
                .iter()
                .zip(&steps)
                .flat_map(|(c, t)| t.windows(2).map(move |w| (c, w[0], w[1])));
            if let Some(repaired) =
                attempt(self.curves[0][0], chords, clamps, &mut budget.sampling)?
            {
                return Ok(Some(repaired));
            }
        }
        Ok(None)
    }
}

fn initial_parameters() -> Vec<Parameters> {
    let mut families = Vec::new();
    for lead_fractions in [
        [0.0, 0.0],
        [0.125, 0.0],
        [0.0, 0.125],
        [0.125, 0.125],
        [0.25, 0.0],
        [0.0, 0.25],
        [0.25, 0.125],
        [0.125, 0.25],
        [0.25, 0.25],
    ] {
        for tangent_ratio in [1.0, 0.5, 2.0, 0.25, 4.0, 0.125, 8.0, FRAC_1_SQRT_2, SQRT_2] {
            families.push(Parameters {
                lead_fractions,
                tangent_ratio,
            });
        }
    }
    families
}

pub(super) fn search(
    reference: &[Control],
    source: &[Vec3],
    clamps: [Option<Vec3>; 2],
    reference_arc: f64,
    old_fit: quality::Fit,
    budget: &mut SearchBudget,
    pool: &mut ProposalPool,
) -> Result<()> {
    let first = &reference[0];
    let last = &reference[reference.len() - 1];
    for refined in [false, true] {
        let families = if refined {
            refined::parameters(first, last)
        } else {
            initial_parameters()
        };
        let mut shapes = Vec::with_capacity(families.len());
        for parameters in families {
            budget.sampling.sample(10)?;
            if let Some(shape) = Shape::new(first, last, parameters) {
                shapes.push((shape.rank(source, budget)?, shape));
            }
        }
        shapes.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (_, shape) in shapes.into_iter().take(if refined { 32 } else { 16 }) {
            let fit = budget.fit(&shape.curves, source)?;
            if !fit.within(old_fit) {
                continue;
            }
            let program = match shape.emit(clamps, budget)? {
                None if refined => refined::emit(&shape, clamps, budget)?,
                result => result,
            };
            if let Some(repaired) = program {
                pool.insert(
                    Proposal {
                        repaired,
                        method: Some(RecoveryMethod::TangentBiarc(shape.parameters)),
                        controls: shape.curves,
                        kept_knot: None,
                        factors: shape.handle_factors,
                        score: fit.score(),
                    },
                    reference_arc,
                );
            }
        }
        if !pool.programs.is_empty() {
            break;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_short_entry_lead_recovers_the_complete_source_turn() {
        let source = [
            [0.0, 0.0, 0.0],
            [-1.19, 0.0, -0.45],
            [-3.44, 0.0, -2.78],
            [-5.44, 0.0, -6.48],
        ];
        let clamps = [
            unit([-0.93555, 0.0, -0.35320]),
            unit([-0.38407, 0.0, -0.92330]),
        ];
        let options = candidates(&source, clamps).unwrap();
        let selected = options.first().expect("qualified program for the turn");
        let Some(RecoveryMethod::TangentBiarc(parameters)) = selected.observation.method else {
            panic!("expected tangent arcs");
        };
        assert_eq!(parameters.lead_fractions, [1.0 / 16.0, 0.0]);
        assert!(
            selected
                .observation
                .candidate_fit_m
                .within(selected.observation.reference_fit_m)
        );
    }

    #[test]
    fn independent_arc_counts_replay_chord_deviation_and_both_welds() {
        let (entry, exit) = ([1.0, 0.0, 0.0], [0.0, 0.6, 0.8]);
        let (start, end) = ([10.0, 20.0, 30.0], [18.0, 23.6, 34.8]);
        let first = controls(SpanCurve::Line(start, end, entry));
        let last = controls(SpanCurve::Line(start, end, exit));
        let shape = Shape::new(
            &first,
            &last,
            Parameters {
                lead_fractions: [0.125, 0.25],
                tangent_ratio: 2.0,
            },
        )
        .unwrap();
        let budget = || SearchBudget {
            partitions: Units(32_768),
            sampling: Units(32_000_000),
            fit: Units(0),
        };
        // 第一段弧仅转约 1.41°，单弦的曲线偏差超过 10 mm，须独立增加弦数。
        assert!(
            shape
                .emit([Some(entry), Some(exit)], &mut budget())
                .unwrap()
                .is_none()
        );
        assert!(
            refined::emit(&shape, [Some(entry), Some(exit)], &mut budget())
                .unwrap()
                .is_some()
        );
        assert!(
            refined::emit(&shape, [Some(exit), Some(exit)], &mut budget())
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn short_turn_selects_tangent_arcs_after_existing_families() {
        let source = [
            [0.0, 0.0, 0.0],
            [1.82, 0.0, -0.36],
            [3.06, 0.0, -0.66],
            [4.25, 0.0, -1.12],
            [5.92, 0.0, -1.93],
        ];
        let clamps = [unit([5.0, 0.0, -1.0]), unit([13.0, 0.0, -9.0])];
        let options = candidates(&source, clamps).unwrap();
        let selected = options.first().expect("qualified tangent arcs");
        let evidence = &selected.observation;
        let Some(RecoveryMethod::TangentBiarc(parameters)) = evidence.method else {
            panic!("expected both tangent arcs to be reconstructed");
        };
        assert!(parameters.tangent_ratio > 0.0);
        assert!(evidence.candidate_fit_m.within(evidence.reference_fit_m));
        let points = line_points(&selected.repaired.program).unwrap();
        assert_eq!(points.first(), source.first());
        assert_eq!(points.last(), source.last());
    }

    #[test]
    fn arc_pair_joins_the_fixed_directions_in_an_inclined_plane() {
        let (entry, exit) = ([1.0, 0.0, 0.0], [0.0, 0.6, 0.8]);
        let (start, end) = ([10.0, 20.0, 30.0], [20.0, 27.2, 39.6]);
        let first = controls(SpanCurve::Line(start, end, entry));
        let last = controls(SpanCurve::Line(start, end, exit));
        let parameters = Parameters {
            lead_fractions: [0.125, 0.25],
            tangent_ratio: 2.0,
        };
        let shape = Shape::new(&first, &last, parameters).unwrap();
        let [lead, left, right, tail] = shape.curves.as_slice() else {
            panic!("two arcs with leads");
        };
        assert_eq!((lead[0], tail[3]), (start, end));
        assert_eq!((left[4], right[5]), (entry, exit));
        for pair in shape.curves.windows(2) {
            assert_eq!(pair[0][3], pair[1][0]);
            assert!(dot(pair[0][5], pair[1][4]) > 1.0 - 1e-12);
        }
        for (curve, factor) in [left, right].into_iter().zip(shape.handle_factors) {
            let handle = norm(sub(curve[3], curve[0])) * factor / 3.0;
            assert!((norm(sub(curve[1], curve[0])) - handle).abs() < 1e-12);
            assert!((norm(sub(curve[3], curve[2])) - handle).abs() < 1e-12);
        }
        let mut budget = SearchBudget {
            partitions: Units(10),
            sampling: Units(20_000),
            fit: Units(0),
        };
        assert!(
            shape
                .emit([Some(entry), Some(exit)], &mut budget)
                .unwrap()
                .is_some()
        );
        let error = shape.rank(&[start, end], &mut budget).unwrap_err();
        assert_eq!(
            error.model_fault().map(|(fault, _)| fault),
            Some(crate::ModelFault::BudgetSourceFit),
            "{error}"
        );
    }
}
