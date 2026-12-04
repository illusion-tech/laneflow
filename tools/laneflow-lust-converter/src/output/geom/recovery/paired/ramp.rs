//! 各端沿给定方向开始用等长小弦转向，再以中间的一条弦连接。
use super::*;

use super::super::ramp::Ramp;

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
            work.partitions
                .take(1)
                .ok_or_else(|| Error::SumoModel("paired_budget_stopped: partitions".into()))?;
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
