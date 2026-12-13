//! 各端沿给定方向开始用等长小弦转向，再以中间的一条弦连接。
use super::*;
use crate::ModelFault;

#[derive(Clone, Copy)]
struct Ramp {
    step: f64,
    length: f64,
}

impl Ramp {
    fn leg(
        self,
        [a, b]: [Vec3; 2],
        bearings: [f64; 2],
        samples: &mut Units,
    ) -> Result<Option<Vec<Vec3>>> {
        let axis = bearing(sub(b, a));
        let mut middle = axis;
        // 两端小弦的数量由中弦方向决定。方向收敛失败就放弃这一构造。
        for _ in 0..16 {
            samples.sample(24)?;
            let mut rays = [vec![a], vec![b]];
            let mut ends = [a, b];
            let mut last = bearings;
            for side in [0, 1] {
                let turn = wrapped(middle - bearings[side]);
                let n = (turn.abs() / self.step).ceil().max(1.) as u32;
                samples.sample(u64::from(n) * 12)?;
                let length = if side == 0 { self.length } else { -self.length };
                for j in 0..n {
                    last[side] = bearings[side] + f64::from(j) * self.step.copysign(turn);
                    ends[side] = add(ends[side], scale(direction(last[side]), length));
                    rays[side].push(ends[side]);
                }
            }
            let delta = sub(ends[1], ends[0]);
            middle = bearing(delta);
            if norm(delta) < self.length || wrapped(middle - axis).abs().to_degrees() > 70. {
                return Ok(None);
            }
            if last
                .into_iter()
                .all(|h| wrapped(middle - h).abs() <= self.step + 0.025_f64.to_radians())
            {
                let [mut front, back] = rays;
                front.extend(back.into_iter().rev());
                return Ok(Some(front));
            }
        }
        Ok(None)
    }
}

fn support(a: Vec3, pivot: Vec3, b: Vec3, inset: f64, bias: f64) -> (Vec3, f64) {
    let start = bearing(sub(pivot, a));
    let turn = wrapped(bearing(sub(b, pivot)) - start);
    let h = start + 0.5 * turn;
    let normal = direction(h + std::f64::consts::FRAC_PI_2.copysign(turn));
    (add(pivot, scale(normal, inset)), h + bias)
}

pub(super) fn paths(
    source: &[Vec3],
    headings: [f64; 2],
    allowance: f64,
    work: &mut Window,
    mut consider: impl FnMut(Vec<Vec3>, &mut Units) -> Result<()>,
) -> Result<()> {
    let first = (source[0], headings[0]);
    let last = (source[source.len() - 1], headings[1]);
    for (step, length) in [(4.55_f64, 0.1017), (4.76, 0.10077), (4.40, 0.1017)] {
        let ramp = Ramp {
            step: step.to_radians(),
            length,
        };
        let mut through = |supports: &[(Vec3, f64)]| {
            work.partitions.take(1).ok_or_else(|| {
                ModelFault::PairedBudgetPartitions.because("paired_budget_stopped: partitions")
            })?;
            let mut from = first;
            let mut path = vec![first.0];
            for &to in supports.iter().chain([&last]) {
                let Some(leg) = ramp.leg([from.0, to.0], [from.1, to.1], &mut work.sampling)?
                else {
                    return Ok(());
                };
                path.extend(leg.into_iter().skip(1));
                from = to;
            }
            consider(path, &mut work.sampling)
        };
        through(&[])?;
        if source.len() > 3 {
            for inset in [0.20, 0.45, 0.65] {
                let knots = source
                    .windows(3)
                    .map(|w| support(w[0], w[1], w[2], allowance * inset, 0.))
                    .collect::<Vec<_>>();
                through(&knots)?;
            }
        }
        for &pivot in &source[1..source.len() - 1] {
            // 源折点过密时保留单个支点，沿角平分线的小邻域搜索支撑方向。
            for bias in [-6_f64, 0., 6.] {
                for inset in [0., 0.25, 0.50, 0.75] {
                    through(&[support(
                        first.0,
                        pivot,
                        last.0,
                        allowance * inset,
                        bias.to_radians(),
                    )])?;
                }
            }
        }
    }
    Ok(())
}
