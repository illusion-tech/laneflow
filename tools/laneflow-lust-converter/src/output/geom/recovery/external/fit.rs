//! 与同表示拟合相同的 64 区间估计；包围盒仅用于跳过不可能改善最小距离的弦组。

use super::*;
use quality::{Fit, STEPS, chord_error};

/// 包围盒筛选前的上界，用于给原提案保留资格费用。
pub(super) fn work_bound(curves: usize, spans: usize) -> (usize, usize) {
    let intervals = spans * STEPS;
    let forward = (1 + curves * (5 + 4 * STEPS)) * spans;
    let reverse = (2 * intervals).saturating_mul(1 + curves * STEPS);
    let index = curves * (STEPS + 1) + 2 * intervals * (curves + curves.div_ceil(32));
    (forward.saturating_add(reverse), index)
}

pub(super) fn indexed_fit(curves: &[Control], source: &[Vec3], budget: &mut Budget) -> Option<Fit> {
    #[derive(Clone, Copy)]
    struct Bounds {
        lo: Vec3,
        hi: Vec3,
    }
    impl Bounds {
        fn empty() -> Self {
            Self {
                lo: [f64::INFINITY; 3],
                hi: [f64::NEG_INFINITY; 3],
            }
        }
        fn push(&mut self, p: Vec3) {
            for (i, v) in p.into_iter().enumerate() {
                self.lo[i] = self.lo[i].min(v);
                self.hi[i] = self.hi[i].max(v);
            }
        }
        fn lower2(&self, p: Vec3) -> f64 {
            let dx = (self.lo[0] - p[0]).max(p[0] - self.hi[0]).max(0.0);
            let dz = (self.lo[2] - p[2]).max(p[2] - self.hi[2]).max(0.0);
            dx * dx + dz * dz
        }
    }
    if curves.is_empty() {
        return None;
    }
    budget.take(Resource::ReferenceChords, curves.len())?;
    let width = source.len() - 1;
    budget.take(Resource::Distance, (curves.len() + 1) * width)?;
    budget.take(Resource::Index, curves.len() * STEPS)?;

    let dist = |p, a, b| {
        if a == b {
            norm(sub(p, a))
        } else {
            distance_to_chord(p, a, b)
        }
    };
    let from_source = |p| {
        source
            .windows(2)
            .map(|s| dist(p, s[0], s[1]))
            .fold(f64::INFINITY, f64::min)
    };
    // 每个参考端点到来源的最短距离，都是整条参考正向误差的下界。
    let seed = curves
        .iter()
        .map(|c| from_source(c[0]))
        .fold(from_source(curves.last().unwrap()[3]), f64::max);
    let mut forward = 0.0_f64;
    let mut curve_error = 0.0_f64;
    let mut chords = Vec::with_capacity(curves.len() * STEPS);
    let mut boxes = Vec::with_capacity(curves.len());
    for c in curves {
        let cubic = [c[0], c[1], c[2], c[3]];
        budget.take(Resource::Distance, 4 * width)?;
        let coarse_upper = source
            .windows(2)
            .map(|s| {
                cubic
                    .iter()
                    .map(|&p| dist(p, s[0], s[1]))
                    .fold(0.0, f64::max)
            })
            .fold(f64::INFINITY, f64::min);
        // 控制多边形到同一条来源弦的最坏偏差，也界住该曲线的全部子段。
        let test_forward = coarse_upper + 1e-7 >= forward.max(seed - 1e-7);
        if test_forward {
            budget.take(Resource::Distance, 4 * width * STEPS)?;
        }
        let mut bounds = Bounds::empty();
        for k in 0..STEPS {
            let part = restricted(
                cubic,
                k as f64 / STEPS as f64,
                (k + 1) as f64 / STEPS as f64,
            );
            if test_forward {
                let best = source
                    .windows(2)
                    .map(|s| {
                        part.iter()
                            .map(|&p| dist(p, s[0], s[1]))
                            .fold(0.0, f64::max)
                    })
                    .fold(f64::INFINITY, f64::min);
                forward = forward.max(best);
            }
            curve_error = curve_error.max(chord_error(part, part[0], part[3]));
            chords.push([part[0], part[3]]);
            bounds.push(part[0]);
            bounds.push(part[3]);
        }
        boxes.push(bounds);
    }
    budget.take(Resource::Index, boxes.len())?;
    let superboxes = boxes
        .chunks(32)
        .map(|bs| {
            let mut bound = Bounds::empty();
            for b in bs {
                bound.push(b.lo);
                bound.push(b.hi);
            }
            bound
        })
        .collect::<Vec<_>>();
    let mut reverse = 0.0_f64;
    // 上一个来源区间的最优子弦给本区间一个上界，再按组、按参考弦缩小范围。
    let mut previous = 0;
    for w in source.windows(2) {
        for k in 0..STEPS {
            let a = add(w[0], scale(sub(w[1], w[0]), k as f64 / STEPS as f64));
            let b = add(w[0], scale(sub(w[1], w[0]), (k + 1) as f64 / STEPS as f64));
            let value = |c: [Vec3; 2]| dist(a, c[0], c[1]).max(dist(b, c[0], c[1]));
            budget.take(Resource::Distance, 2)?;
            let mut best = value(chords[previous]);
            for (j, sb) in superboxes.iter().enumerate() {
                budget.take(Resource::Index, 2)?;
                let limit = best + 1e-7;
                if sb.lower2(a).max(sb.lower2(b)) > limit * limit {
                    continue;
                }
                for (index, bb) in boxes.iter().enumerate().skip(j * 32).take(32) {
                    budget.take(Resource::Index, 2)?;
                    let limit = best + 1e-7;
                    if bb.lower2(a).max(bb.lower2(b)) > limit * limit {
                        continue;
                    }
                    budget.take(Resource::Distance, 2 * STEPS)?;
                    for (offset, &chord) in chords[index * STEPS..(index + 1) * STEPS]
                        .iter()
                        .enumerate()
                    {
                        let upper = value(chord);
                        if upper < best {
                            best = upper;
                            previous = index * STEPS + offset;
                        }
                    }
                }
            }
            reverse = reverse.max(best);
        }
    }

    Some(Fit {
        curve_to_source_estimate_m: forward,
        source_to_curve_estimate_m: reverse + curve_error,
    })
}
