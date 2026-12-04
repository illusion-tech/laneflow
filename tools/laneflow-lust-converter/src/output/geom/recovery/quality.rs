//! 双向来源拟合的确定性估计。每次点到线段的距离求值消耗一个单位。

use super::*;
use serde::Serialize;

pub(crate) trait DistanceBudget {
    fn charge(&mut self, n: u64) -> bool;
}

pub(super) const STEPS: usize = 64;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub(crate) struct Fit {
    pub(crate) curve_to_source_estimate_m: f64,
    pub(crate) source_to_curve_estimate_m: f64,
}

impl Fit {
    pub(crate) fn within(self, reference: Self) -> bool {
        self.curve_to_source_estimate_m <= reference.curve_to_source_estimate_m
            && self.source_to_curve_estimate_m <= reference.source_to_curve_estimate_m
    }

    pub(crate) fn score(self) -> [f64; 2] {
        [
            self.curve_to_source_estimate_m
                .max(self.source_to_curve_estimate_m),
            self.curve_to_source_estimate_m + self.source_to_curve_estimate_m,
        ]
    }
}

pub(super) fn fragment(c: &Control, k: usize) -> [Vec3; 4] {
    restricted(
        [c[0], c[1], c[2], c[3]],
        k as f64 / STEPS as f64,
        (k + 1) as f64 / STEPS as f64,
    )
}

pub(super) fn distance(p: Vec3, a: Vec3, b: Vec3, budget: &mut impl DistanceBudget) -> Option<f64> {
    if !budget.charge(1) {
        return None;
    }
    Some(if a == b {
        norm(sub(p, a))
    } else {
        distance_to_chord(p, a, b)
    })
}

pub(crate) fn fit(
    curves: &[Control],
    source: &[Vec3],
    budget: &mut impl DistanceBudget,
) -> Option<Fit> {
    evaluate_fit::<true>(curves, source, budget)
}

/// 独立复核完整求值，每条来源线段与每条三次曲线配对实扣 8,448 次距离。
pub(crate) fn review_fit(
    curves: &[Control],
    source: &[Vec3],
    budget: &mut impl DistanceBudget,
) -> Option<Fit> {
    evaluate_fit::<false>(curves, source, budget)
}

fn evaluate_fit<const PRUNE: bool>(
    curves: &[Control],
    source: &[Vec3],
    budget: &mut impl DistanceBudget,
) -> Option<Fit> {
    assert!(source.windows(2).all(|w| norm(sub(w[1], w[0])) > 0.0));
    let mut forward = 0.0_f64;
    let mut reference_error = 0.0_f64;
    let mut chords = Vec::with_capacity(curves.len() * STEPS);
    for c in curves {
        for k in 0..STEPS {
            let part = fragment(c, k);
            let mut best = f64::INFINITY;
            for w in source.windows(2) {
                let mut upper = 0.0_f64;
                for p in part {
                    upper = upper.max(distance(p, w[0], w[1], budget)?);
                    // 当前目标段的最大值已经不可能降低 best。
                    if PRUNE && upper >= best {
                        break;
                    }
                }
                best = best.min(upper);
                // 后续目标只会降低 best，这个子区间不能再提高全局最坏值。
                if PRUNE && best <= forward {
                    break;
                }
            }
            forward = forward.max(best);
            reference_error = reference_error.max(chord_error(part, part[0], part[3]));
            chords.push([part[0], part[3]]);
        }
    }
    let mut reverse = 0.0_f64;
    for w in source.windows(2) {
        for k in 0..STEPS {
            let a = add(w[0], scale(sub(w[1], w[0]), k as f64 / STEPS as f64));
            let b = add(w[0], scale(sub(w[1], w[0]), (k + 1) as f64 / STEPS as f64));
            let mut best = f64::INFINITY;
            for chord in &chords {
                let left = distance(a, chord[0], chord[1], budget)?;
                // 极短弦可能使 left 为 NaN，此时仍由 max 取另一端的距离。
                if PRUNE && left >= best {
                    continue;
                }
                best = best.min(left.max(distance(b, chord[0], chord[1], budget)?));
                if PRUNE && best <= reverse {
                    break;
                }
            }
            reverse = reverse.max(best);
        }
    }
    Some(Fit {
        curve_to_source_estimate_m: forward,
        source_to_curve_estimate_m: reverse + reference_error,
    })
}

pub(crate) fn chord_error(part: [Vec3; 4], a: Vec3, b: Vec3) -> f64 {
    let line = [
        a,
        add(a, scale(sub(b, a), 1.0 / 3.0)),
        add(a, scale(sub(b, a), 2.0 / 3.0)),
        b,
    ];
    (0..4)
        .map(|i| norm(sub(part[i], line[i])))
        .fold(0.0, f64::max)
}

pub(crate) fn polyline_fit(
    points: &[Vec3],
    source: &[Vec3],
    budget: &mut impl DistanceBudget,
) -> Option<Fit> {
    fn directed(
        a: &[Vec3],
        b: &[Vec3],
        steps: usize,
        budget: &mut impl DistanceBudget,
    ) -> Option<f64> {
        let mut worst = 0.0_f64;
        for w in a.windows(2) {
            for k in 0..steps {
                let left = add(w[0], scale(sub(w[1], w[0]), k as f64 / steps as f64));
                let right = add(w[0], scale(sub(w[1], w[0]), (k + 1) as f64 / steps as f64));
                let mut best = f64::INFINITY;
                for target in b.windows(2) {
                    best = best.min(
                        distance(left, target[0], target[1], budget)?
                            .max(distance(right, target[0], target[1], budget)?),
                    );
                }
                worst = worst.max(best);
            }
        }
        Some(worst)
    }
    Some(Fit {
        curve_to_source_estimate_m: directed(points, source, STEPS, budget)?,
        source_to_curve_estimate_m: directed(source, points, STEPS, budget)?,
    })
}

#[cfg(test)]
mod tests;
