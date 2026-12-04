//! 在水平回转的内侧选支点，沿切向向两端分配小弦。始终采用原双向拟合。
use super::*;
use crate::output::proximity;
use source_turn::{bearing, wrapped};

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Parameters {
    support: Vec3,
    minimum_chord_m: f64,
    increment_degrees: f64,
    incoming_share: f64,
}

pub(super) struct Apex {
    tangent: Vec3,
    sign: f64,
    ends: [Vec3; 2],
}

impl Apex {
    pub(super) fn new(
        source: &[Vec3],
        clamps: [Option<Vec3>; 2],
        eligible: impl FnOnce() -> Option<f64>,
    ) -> Option<Self> {
        let [a, b, c, d, e] = *source else {
            return None;
        };
        let [Some(start), Some(finish)] = clamps else {
            return None;
        };
        if source.iter().any(|p| p[1] != a[1])
            || start[1] != 0.
            || finish[1] != 0.
            || angle_rad(start, finish) <= 121_f64.to_radians()
        {
            return None;
        }
        let v = unit(sub(c, b))?;
        let w = unit(sub(d, c))?;
        let sign = wrapped(bearing(w) - bearing(v)).signum();
        let tangent = unit(add(v, w))?;
        if [[a, b, c], [c, d, e]]
            .iter()
            .any(|s| wrapped(bearing(sub(s[2], s[1])) - bearing(sub(s[1], s[0]))) * sign <= 0.)
        {
            return None;
        }
        // 对此来源的任何 500 mm 候选，LFCA 必先重放来源自身的接触。
        // 只有来源单独已被拒时，才可能让出原来仅供显式资格使用的名额。
        let width_m = eligible()?;
        let lane = proximity::Lane {
            source,
            published: source,
            width_m,
        };
        (proximity::same_lane(lane, &mut 128) == Err(proximity::Rejection::Unproven)).then_some(
            Self {
                sign,
                tangent,
                ends: [start, finish],
            },
        )
    }

    pub(super) fn search(
        &self,
        src: &[Vec3],
        reference: quality::Fit,
        work: &mut SearchBudget,
        best: &mut Option<Proposal>,
    ) -> Result<()> {
        work.sampling.sample(256)?;
        let t = self.tangent;
        let normal = scale([-t[2], 0., t[0]], self.sign);
        let allowance = reference.source_to_curve_estimate_m;
        for (increment, minimum) in [(4.84_f64, 0.1003), (4.78, 0.1003), (4.72, 0.1017)] {
            let ramp = ramp::Ramp {
                step: increment.to_radians(),
                length: minimum,
            };
            for drop in [0.98, 0.92, 0.85] {
                for side in [0., -0.06, 0.06] {
                    let pivot = add(
                        src[2],
                        scale(add(scale(normal, drop), scale(t, side)), allowance),
                    );
                    for share in [0.5, 0.25, 0.75] {
                        work.partition()?;
                        work.sampling.sample(32)?;
                        let left = bearing(t) - share * ramp.step * self.sign;
                        let right = left + ramp.step * self.sign;
                        let Some(mut path) = ramp.leg(
                            [src[0], pivot],
                            [bearing(self.ends[0]), left],
                            &mut work.sampling,
                        )?
                        else {
                            continue;
                        };
                        let Some(tail) = ramp.leg(
                            [pivot, src[4]],
                            [right, bearing(self.ends[1])],
                            &mut work.sampling,
                        )?
                        else {
                            continue;
                        };
                        path.extend(tail.into_iter().skip(1));
                        if path.len() > MAX_PIECES as usize + 1 {
                            continue;
                        }
                        work.sampling.sample(20 * path.len() as u64)?;
                        let canonical = path
                            .iter()
                            .map(|&p| quantize_vec3(p).map(f64::from))
                            .collect::<Vec<_>>();
                        let score = source_turn::coarse_fit_ratio(
                            &canonical,
                            src,
                            reference,
                            &mut work.fit,
                        )?
                        .max(source_turn::coarse_fit_ratio(
                            &path,
                            src,
                            reference,
                            &mut work.fit,
                        )?);
                        if score > 1. || best.as_ref().is_some_and(|p| p.score[0] <= score) {
                            continue;
                        }
                        let controls = line_controls(&path);
                        let Some(repaired) = attempt_for_profile(
                            src[0],
                            controls.iter().map(|c| (c, 0., 1.)),
                            self.ends.map(Some),
                            &mut work.sampling,
                            GeometryDirectionProfile::Compact5Deg,
                        )?
                        else {
                            continue;
                        };
                        let params = Parameters {
                            support: pivot,
                            minimum_chord_m: minimum,
                            increment_degrees: increment,
                            incoming_share: share,
                        };
                        *best = Some(Proposal {
                            repaired,
                            controls,
                            method: Some(RecoveryMethod::ApexTurn(params)),
                            kept_knot: None,
                            factors: [1.; 2],
                            score: [score, 0.],
                        });
                    }
                }
            }
        }
        Ok(())
    }
}

/// 规范顶点是首尾分片保留的端点，来源中点也是第三条来源弦的零站。
/// 复用稠密复核的目标分片与距离，严格超界才能跳过这个候选。
pub(super) fn excludes(
    points: &[Vec3],
    source: &[Vec3],
    fit: quality::Fit,
    work: &mut Units,
) -> Option<bool> {
    for &p in points {
        let mut outside = true;
        for w in source.windows(2) {
            let d = quality::distance(p, w[0], w[1], work)?;
            if !d.is_finite() || d <= fit.curve_to_source_estimate_m {
                outside = false;
                break;
            }
        }
        if outside {
            return Some(true);
        }
    }
    for c in line_controls(points) {
        for k in 0..quality::STEPS {
            let part = quality::fragment(&c, k);
            let d = quality::distance(source[2], part[0], part[3], work)?;
            if !d.is_finite() || d <= fit.source_to_curve_estimate_m {
                return Some(false);
            }
        }
    }
    Some(true)
}

#[cfg(test)]
mod tests;
