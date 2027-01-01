use laneflow_static_network::vehicle::{Failure, MeasurementBudget, ReferenceSection, Wheel};

use crate::{Coupling, Trial};

/// 下轮廓分段。相接的两个闭区间都要检查。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Front,
    BetweenAxles,
    Rear,
}

/// 一行余量对应一项约束。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Constraint {
    Compression(Wheel),
    Droop(Wheel),
    FrontDifference,
    RearDifference,
    Ground(Part),
}

/// 对整段余量或违规见证的判定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Pass,
    Fail,
    Unproven,
}

impl Constraint {
    /// 按取等规则核对最小余量的上下界，单位米。非法包络不产生裁决。
    #[must_use]
    pub fn classify(self, [lo, hi]: [f64; 2]) -> Verdict {
        if !lo.is_finite() || !hi.is_finite() || lo > hi {
            return Verdict::Unproven;
        }
        let permits = |value| match self {
            Self::Ground(_) => value > 0.,
            _ => value >= 0.,
        };
        if permits(lo) {
            Verdict::Pass
        } else if !permits(hi) {
            Verdict::Fail
        } else {
            Verdict::Unproven
        }
    }
}

const WHEELS: [Wheel; 4] = [
    Wheel::FrontLeft,
    Wheel::FrontRight,
    Wheel::RearLeft,
    Wheel::RearRight,
];

pub(crate) const CONSTRAINTS: [Constraint; 13] = [
    Constraint::Compression(WHEELS[0]),
    Constraint::Droop(WHEELS[0]),
    Constraint::Compression(WHEELS[1]),
    Constraint::Droop(WHEELS[1]),
    Constraint::Compression(WHEELS[2]),
    Constraint::Droop(WHEELS[2]),
    Constraint::Compression(WHEELS[3]),
    Constraint::Droop(WHEELS[3]),
    Constraint::FrontDifference,
    Constraint::RearDifference,
    Constraint::Ground(Part::Front),
    Constraint::Ground(Part::BetweenAxles),
    Constraint::Ground(Part::Rear),
];

/// 余量来源。行程从实际起点量起，车底另定位到局部前、左坐标闭区间。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Location {
    pub travel_nm: [u64; 2],
    pub patch_m: Option<[[f64; 2]; 2]>,
}

/// 已检查部分的最小余量包络。下界和见证上界可以来自不同位置。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Minimum {
    pub constraint: Constraint,
    pub metres: [f64; 2],
    pub lower_at: Location,
    pub upper_at: Location,
}

impl Minimum {
    pub(crate) fn include(&mut self, other: Self) {
        if other.metres[0] < self.metres[0] {
            self.metres[0] = other.metres[0];
            self.lower_at = other.lower_at;
        }
        if other.metres[1] < self.metres[1] {
            self.metres[1] = other.metres[1];
            self.upper_at = other.upper_at;
        }
    }
}

// TwoSum 的低位给出实际舍入方向。精确加减不扩大，保留行程取等及车底相切。
// 非有限结果上送为未证，不能靠饱和运算签发裁决。
pub(crate) fn add(a: f64, b: f64) -> [f64; 2] {
    let sum = a + b;
    let v = sum - a;
    let error = (a - (sum - v)) + (b - v);
    [
        if error < 0. { sum.next_down() } else { sum },
        if error > 0. { sum.next_up() } else { sum },
    ]
}

type Range = [f64; 2];

fn plus(a: Range, b: Range) -> Range {
    [add(a[0], b[0])[0], add(a[1], b[1])[1]]
}
fn minus(a: Range, b: Range) -> Range {
    plus(a, [-b[1], -b[0]])
}

fn absolute([lo, hi]: Range) -> Range {
    [lo.max(-hi).max(0.), lo.abs().max(hi.abs())]
}

fn wheel_margins(trial: &Trial<'_>, gaps: [Range; 4]) -> [Range; 10] {
    let mut margins = [[0.; 2]; 10];
    let mut reference = [[0.; 2]; 4];
    for (i, w) in trial.wheels.iter().enumerate() {
        reference[i] = minus(w.zero_m, gaps[i]);
        let d = reference[i];
        margins[2 * i] = minus([w.compression_m; 2], d);
        margins[2 * i + 1] = plus([w.droop_m; 2], d);
    }
    // 四轮均从同一套调整后的姿态求高。差值对两个端点的误差做保守外包。
    let Coupling::IndependentAxles { front_m, rear_m } = trial.coupling;
    for (i, limit) in [front_m, rear_m].into_iter().enumerate() {
        let delta = minus(reference[2 * i], reference[2 * i + 1]);
        margins[8 + i] = minus([limit; 2], absolute(delta));
    }
    margins
}

pub(crate) struct Leaf {
    pub values: [Option<Minimum>; 13],
    pub centre_lower: [f64; 13],
    pub variation: [f64; 3],
}

impl Leaf {
    pub fn measure(
        section: &ReferenceSection<'_>,
        trial: &Trial<'_>,
        part: usize,
        at: Location,
        budget: &mut MeasurementBudget<'_>,
    ) -> Result<Self, Failure> {
        let mut values = [None; 13];
        let mut centre_lower = [0.; 13];
        let [lo, hi] = at.travel_nm;
        let mid = lo + (hi - lo) / 2;
        let centre = Location {
            travel_nm: [mid; 2],
            patch_m: at.patch_m.map(|p| p.map(|[a, b]| [a.midpoint(b); 2])),
        };
        let mut record = |index: usize, full: Range, witness: Range| -> Result<(), Failure> {
            let metres = [full[0], witness[1].min(full[1])];
            centre_lower[index] = full[0].max(witness[0]);
            if !full.into_iter().chain(witness).all(f64::is_finite)
                || centre_lower[index] > metres[1]
            {
                return Err(Failure::Pose);
            }
            values[index] = Some(Minimum {
                constraint: CONSTRAINTS[index],
                metres,
                lower_at: at,
                upper_at: centre,
            });
            Ok(())
        };
        let mut variation = [0_f64; 3];
        if let Some([a, b]) = at.patch_m {
            let gap = section.surface_gap([a, b, trial.underside_m[part]], budget)?;
            budget.charge()?;
            record(10 + part, gap.vertical_m, gap.centre_m)?;
            variation = gap.variation_m;
        } else {
            let axle = trial.track.axles;
            let mut whole = [[0.; 2]; 4];
            let mut centres = [[0.; 2]; 4];
            for i in 0..4 {
                let x = if i < 2 { axle.wheelbase_m } else { 0. };
                let y = if i % 2 == 0 {
                    axle.half_track_m
                } else {
                    -axle.half_track_m
                };
                let gap = section.surface_gap([[x; 2], [y; 2], [0.; 2]], budget)?;
                whole[i] = gap.vertical_m;
                centres[i] = gap.centre_m;
                variation[0] = variation[0].max(gap.variation_m[0]);
            }
            for _ in 0..20 {
                budget.charge()?;
            }
            let full = wheel_margins(trial, whole);
            let witness = wheel_margins(trial, centres);
            for i in 0..10 {
                record(i, full[i], witness[i])?;
            }
        }
        Ok(Self {
            values,
            centre_lower,
            variation,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn touch_is_contact_but_a_wheel_may_reach_the_limit() {
        let travel = Constraint::Droop(Wheel::RearLeft);
        let clearance = Constraint::Ground(Part::Rear);
        let zero = add(0.55, -0.55);
        assert_eq!(zero, [0.; 2]);
        assert_eq!(travel.classify(zero), Verdict::Pass);
        assert_eq!(clearance.classify(zero), Verdict::Fail);
        assert_eq!(travel.classify([-0., 0.]), Verdict::Pass);
        assert_eq!(clearance.classify([-0., 0.]), Verdict::Fail);
        for c in CONSTRAINTS {
            assert_eq!(c.classify([1e-6, -1e-6]), Verdict::Unproven);
            assert_eq!(c.classify([0., f64::INFINITY]), Verdict::Unproven);
            assert_eq!(c.classify([-1e-6; 2]), Verdict::Fail);
            assert_eq!(c.classify([1e-6; 2]), Verdict::Pass);
            assert_eq!(c.classify([-1e-6, 1e-6]), Verdict::Unproven);
            assert_eq!(c.classify([f64::NAN; 2]), Verdict::Unproven);
        }
        let rounded = add(1., f64::EPSILON / 2.);
        assert_eq!(rounded, [1., 1_f64.next_up()]);
        assert_eq!(
            clearance.classify(minus(rounded, [1.; 2])),
            Verdict::Unproven
        );
    }
}
