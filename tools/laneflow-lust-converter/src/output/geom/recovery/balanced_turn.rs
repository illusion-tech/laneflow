//! 原短内边候选池为空后尝试非单调转弯。相对端点连线表示航向，
//! 先以两端限角，再平衡横向位移，最后以纵向位移确定弦长。
use super::*;
use crate::ModelFault;
use crate::output::source_shape;
use source_turn::{bearing, wrapped};

#[cfg(test)]
mod tests;

const PROFILE: GeometryDirectionProfile = GeometryDirectionProfile::Compact5Deg;
const LIMIT: f64 = 60_f64.to_radians();

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
enum Placement {
    Source,
    ExtendMiddle(f64),
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Parameters {
    chords_before_merge: usize,
    end_offsets_degrees: [f64; 2],
    increment_degrees: f64,
    placement: Placement,
}

struct Frame {
    start: Vec3,
    end: Vec3,
    width: f64,
    axis: f64,
    arc: f64,
    samples: Vec<(f64, f64)>,
    ends: [f64; 2],
}

impl Frame {
    fn new(points: &[Vec3], clamps: [Option<Vec3>; 2]) -> Option<Self> {
        let [Some(first), Some(last)] = clamps else {
            return None;
        };
        let start = points[0];
        let end = *points.last()?;
        let delta = sub(end, start);
        let width = norm(delta);
        if width <= 0.
            || points.len() < 3
            || first[1] != 0.
            || last[1] != 0.
            || points.iter().any(|p| p[1] != start[1])
        {
            return None;
        }
        let axis = bearing(delta);
        let relative = |d| wrapped(bearing(d) - axis);
        let ends = [relative(first), relative(last)];
        let mut arc = 0.;
        let samples = points
            .windows(2)
            .map(|w| {
                let d = sub(w[1], w[0]);
                arc += norm(d);
                (arc, relative(d))
            })
            .collect::<Vec<_>>();
        if arc > 0.101 * f64::from(MAX_PIECES)
            || samples.iter().any(|s| s.1.abs() > LIMIT)
            || ends.iter().any(|d| d.abs() > LIMIT)
        {
            return None;
        }
        Some(Self {
            start,
            end,
            width,
            axis,
            arc,
            samples,
            ends,
        })
    }

    fn headings(&self, n: usize, step: f64, placement: Placement) -> Vec<f64> {
        if placement != Placement::Source {
            return vec![0.; n];
        }
        let mut upper = (0..n)
            .map(|i| {
                let station = (i as f64 + 0.5) * self.arc / n as f64;
                self.samples
                    .iter()
                    .find(|s| s.0 >= station)
                    .expect("source arc covers station")
                    .1
            })
            .collect::<Vec<_>>();
        let mut lower = upper.clone();
        // 前后两遍分别求出与来源方向最接近的限角上包络和下包络。
        // 两者的平均、与端向限角上下界的逐点最大或最小均保留相邻差上限。
        for (j, i) in (1..n)
            .map(|i| (i - 1, i))
            .chain((0..n - 1).rev().map(|i| (i + 1, i)))
        {
            upper[i] = upper[i].max(upper[j] - step);
            lower[i] = lower[i].min(lower[j] + step);
        }
        upper
            .iter()
            .zip(lower)
            .map(|(a, b)| 0.5 * (a + b))
            .collect()
    }

    fn path(&self, param: Parameters, work: &mut Units) -> Result<Option<Vec<Vec3>>> {
        let n = param.chords_before_merge;
        let [a, b] = self.ends;
        let [l, r] = param.end_offsets_degrees.map(f64::to_radians);
        let first = a + l;
        let last = b + r;
        let step = param.increment_degrees.to_radians();
        if (first - last).abs() >= step * (n - 1) as f64 || first.abs().max(last.abs()) > LIMIT {
            return Ok(None);
        }
        work.sample(((20 + self.samples.len()) * n) as u64)?;
        let ideal = self.headings(n, step, param.placement);
        let ranges = (0..n)
            .map(|i| {
                let u = step * i as f64;
                let v = step * (n - 1 - i) as f64;
                (
                    (first - u).max(last - v).max(-LIMIT),
                    (first + u).min(last + v).min(LIMIT),
                )
            })
            .collect::<Vec<_>>();
        if ranges.iter().any(|(lo, hi)| lo > hi) {
            return Ok(None);
        }
        let mut angles = vec![0.; n];
        let mut shift = 0.;
        for _ in 0..18 {
            work.sample((8 * n + 8) as u64)?;
            let (mut x, mut y, mut slope) = (0., 0., 0.);
            let mut free = 0;
            for (i, angle) in angles.iter_mut().enumerate() {
                let (lo, hi) = ranges[i];
                *angle = (ideal[i] + shift).clamp(lo, hi);
                let (sin, cos) = libm::sincos(*angle);
                x += cos;
                y += sin;
                if *angle > lo && *angle < hi {
                    slope += cos;
                }
                if *angle == shift {
                    free += 1;
                }
            }
            // 长度统一时令 Σsin=0。若等长无法配平，在自由方向的中段
            // 分配剩余纵向距离 R，横向残差为 h·Σsin+R·tan(shift)。
            let (length, extra) = if let Placement::ExtendMiddle(h) = param.placement {
                let rest = self.width - h * x;
                y = h * y + rest * libm::tan(shift);
                slope = (h * f64::from(free) + rest / libm::cos(shift)) / libm::cos(shift);
                (h, rest / libm::cos(shift) / f64::from(free.max(1)))
            } else {
                (self.width / x, 0.)
            };
            if y.abs() < 1e-11 {
                if length <= 0.100 || extra < 0. || (extra > 0. && free == 0) {
                    return Ok(None);
                }
                let mut at = self.start;
                let mut points = vec![at];
                for pair in angles.windows(2) {
                    let d = length + if pair[0] == shift { extra } else { 0. };
                    let (sin, cos) = libm::sincos(self.axis + pair[0]);
                    at = add(at, scale([cos, 0., sin], d));
                    if pair[0] != pair[1] {
                        points.push(at);
                    }
                }
                points.push(self.end);
                return Ok(Some(points));
            }
            shift -= (y / slope.max(1e-3)).clamp(-0.1, 0.1);
            if shift.abs() > LIMIT {
                return Ok(None);
            }
        }
        Ok(None)
    }
}

pub(super) fn search(
    points: &[Vec3],
    clamps: [Option<Vec3>; 2],
    budget: &mut SearchBudget,
    pool: &mut ProposalPool,
) -> Result<()> {
    budget.sampling.sample(8 * points.len() as u64)?;
    let Some(frame) = Frame::new(points, clamps) else {
        return Ok(());
    };
    let count = (frame.arc / 0.101).floor() as usize;
    for placement in [
        Placement::Source,
        Placement::ExtendMiddle(0.10035),
        Placement::ExtendMiddle(0.10020),
    ] {
        for end_offsets_degrees in [
            [0., 0.],
            [0.72, -0.72],
            [-0.72, 0.72],
            [0.92, 0.92],
            [-0.92, -0.92],
        ] {
            for adjust in [0, -1, 1, -2, 2] {
                let n = count.saturating_add_signed(adjust);
                if !(3..=MAX_PIECES as usize).contains(&n) {
                    continue;
                }
                for increment_degrees in [4.5, 4.86, 4.88, 4.92] {
                    budget.partition()?;
                    let param = Parameters {
                        chords_before_merge: n,
                        end_offsets_degrees,
                        increment_degrees,
                        placement,
                    };
                    offer(&frame, points, clamps, param, budget, pool)?;
                }
            }
        }
    }
    Ok(())
}

fn offer(
    frame: &Frame,
    points: &[Vec3],
    clamps: [Option<Vec3>; 2],
    param: Parameters,
    budget: &mut SearchBudget,
    pool: &mut ProposalPool,
) -> Result<()> {
    let Some(path) = frame.path(param, &mut budget.sampling)? else {
        return Ok(());
    };
    if path
        .windows(2)
        .any(|w| norm(sub(w[1], w[0])) <= f64::from(QUANTIZED_MIN_SEGMENT_METERS))
    {
        return Ok(());
    }
    let size = (points.len() + path.len()) as u64;
    budget.sampling.sample(16 * size)?;
    budget
        .fit
        .take(2 * size)
        .ok_or_else(|| ModelFault::BudgetSourceFit.because("budget_stopped: source fit"))?;
    let Ok(deviation) = source_shape::measure(points, &path, &[]) else {
        return Ok(());
    };
    if deviation.upper_m > source_shape::MAX_DEVIATION_M
        || (pool.programs.len() == POOL && deviation.upper_m >= pool.programs[POOL - 1].score[0])
    {
        return Ok(());
    }
    let controls = line_controls(&path);
    let Some(repaired) = attempt_for_profile(
        frame.start,
        controls.iter().map(|p| (p, 0., 1.)),
        clamps,
        &mut budget.sampling,
        PROFILE,
    )?
    else {
        return Ok(());
    };
    budget
        .sampling
        .sample(((2 + pool.seen.len()) * path.len() + POOL * POOL) as u64)?;
    pool.insert(
        Proposal {
            repaired,
            controls,
            method: Some(RecoveryMethod::BalancedTurn(param)),
            factors: [1.; 2],
            kept_knot: None,
            score: [deviation.upper_m, 0.],
        },
        frame.arc,
    );

    Ok(())
}
