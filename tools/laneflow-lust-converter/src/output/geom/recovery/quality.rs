//! 双向来源拟合的确定性估计。每次点到线段的距离求值消耗一个单位。

use super::*;
use serde::Serialize;

pub(crate) trait DistanceBudget {
    fn charge(&mut self, n: u64) -> bool;

    /// 一次扣除 `n` 个单位。余额不足时扣完余额，与逐个单位扣到失败为止的结果相同。
    fn charge_or_exhaust(&mut self, n: u64) -> bool {
        if self.charge(n) {
            return true;
        }
        for bit in (0..u64::BITS - n.leading_zeros()).rev() {
            self.charge(1 << bit);
        }
        false
    }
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

fn distance(p: Vec3, a: Vec3, b: Vec3, budget: &mut impl DistanceBudget) -> Option<f64> {
    budget.charge(1).then(|| distance_to(p, a, b))
}

fn distance_to(p: Vec3, a: Vec3, b: Vec3) -> f64 {
    if a == b {
        norm(sub(p, a))
    } else {
        distance_to_chord(p, a, b)
    }
}

/// 一条三次曲线细分出的弦，连同包住它们的球。
struct Block {
    chords: [[Vec3; 2]; STEPS],
    center: Vec3,
    radius: f64,
}

impl Block {
    /// 远大于双精度舍入误差的相对余量，使球外的下界在浮点计算后仍然成立。
    const SLACK: f64 = 1e-9;

    fn new(chords: [[Vec3; 2]; STEPS]) -> Self {
        let center = scale(add(chords[0][0], chords[STEPS - 1][1]), 0.5);
        let reach = chords
            .iter()
            .flatten()
            .map(|&p| norm(sub(p, center)))
            .fold(0.0, f64::max);
        Self {
            chords,
            center,
            radius: reach + Self::SLACK * (reach + norm(center)),
        }
    }

    /// 以 `middle` 为中点、全长为 `span` 的区间，两端到块内任何一条弦的距离是否都大于 `best`。
    /// 两端离中点只有半长，这里按全长放宽。
    fn beyond(&self, middle: Vec3, span: f64, best: f64) -> bool {
        norm(sub(middle, self.center)) * (1.0 - Self::SLACK) > best + span + self.radius
    }
}

/// 独立复核。每条来源线段与每条三次曲线配对固定扣 8,448 次距离，即完整枚举的次数；额度扣足后
/// 跳过不影响结果的距离，数值与完整枚举逐位相同。
pub(crate) fn review_fit(
    curves: &[Control],
    source: &[Vec3],
    budget: &mut impl DistanceBudget,
) -> Option<Fit> {
    assert!(source.windows(2).all(|w| norm(sub(w[1], w[0])) > 0.0));
    let segments = source.len().saturating_sub(1);
    let distances = curves.len() * segments * STEPS * (4 + 2 * STEPS);
    if !budget.charge_or_exhaust(distances as u64) {
        return None;
    }
    let mut forward = 0.0_f64;
    let mut reference_error = 0.0_f64;
    // 相邻区间的最近目标通常相同，从上一次的最近目标开始找。
    let mut nearest = 0;
    let blocks: Vec<_> = curves
        .iter()
        .map(|c| {
            Block::new(std::array::from_fn(|k| {
                let part = restricted(
                    [c[0], c[1], c[2], c[3]],
                    k as f64 / STEPS as f64,
                    (k + 1) as f64 / STEPS as f64,
                );
                let mut best = f64::INFINITY;
                for i in from_hint(nearest, segments) {
                    let mut upper = 0.0_f64;
                    for p in part {
                        upper = upper.max(distance_to(p, source[i], source[i + 1]));
                        if upper >= best {
                            break;
                        }
                    }
                    if upper < best {
                        best = upper;
                        nearest = i;
                    }
                    if best <= forward {
                        break;
                    }
                }
                forward = forward.max(best);
                reference_error = reference_error.max(chord_error(part, part[0], part[3]));
                [part[0], part[3]]
            }))
        })
        .collect();
    let mut reverse = 0.0_f64;
    let mut nearest = 0;
    for w in source.windows(2) {
        let at = |k: usize| add(w[0], scale(sub(w[1], w[0]), k as f64 / STEPS as f64));
        for k in 0..STEPS {
            let (a, b) = (at(k), at(k + 1));
            let middle = scale(add(a, b), 0.5);
            let span = norm(sub(b, a));
            let mut best = f64::INFINITY;
            for i in from_hint(nearest, blocks.len()) {
                if blocks[i].beyond(middle, span, best) {
                    continue;
                }
                for chord in &blocks[i].chords {
                    let left = distance_to(a, chord[0], chord[1]);
                    // 极短弦可能使 left 为 NaN，此时仍由 max 取另一端的距离。
                    if left >= best {
                        continue;
                    }
                    let upper = left.max(distance_to(b, chord[0], chord[1]));
                    if upper < best {
                        best = upper;
                        nearest = i;
                    }
                }
                if best <= reverse {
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

/// `0..len`，先取 `hint`。
fn from_hint(hint: usize, len: usize) -> impl Iterator<Item = usize> {
    (hint..len.min(hint + 1)).chain((0..len).filter(move |&i| i != hint))
}

/// 搜索用的同一估计。每次实际求距扣一个单位，已不可能影响结果的距离不求。
pub(crate) fn fit(
    curves: &[Control],
    source: &[Vec3],
    budget: &mut impl DistanceBudget,
) -> Option<Fit> {
    assert!(source.windows(2).all(|w| norm(sub(w[1], w[0])) > 0.0));
    let mut forward = 0.0_f64;
    let mut reference_error = 0.0_f64;
    let mut chords = Vec::with_capacity(curves.len() * STEPS);
    for c in curves {
        let cubic = [c[0], c[1], c[2], c[3]];
        for k in 0..STEPS {
            let part = restricted(
                cubic,
                k as f64 / STEPS as f64,
                (k + 1) as f64 / STEPS as f64,
            );
            let mut best = f64::INFINITY;
            for w in source.windows(2) {
                let mut upper = 0.0_f64;
                for p in part {
                    upper = upper.max(distance(p, w[0], w[1], budget)?);
                    // 当前目标段的最大值已经不可能降低 best。
                    if upper >= best {
                        break;
                    }
                }
                best = best.min(upper);
                // 后续目标只会降低 best，这个子区间不能再提高全局最坏值。
                if best <= forward {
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
                if left >= best {
                    continue;
                }
                best = best.min(left.max(distance(b, chord[0], chord[1], budget)?));
                if best <= reverse {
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
