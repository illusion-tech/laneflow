//! 同一个必经位置，只允许竖直升降 h ∈ [a,b] 时，轮端和底面点的水平投影不变。
//! 压缩和离地余量随 h 增加，伸张余量随 h 减少。若整个盒的两项上界为 U、V，
//! 分别在 b 和 a 取界可得 U + (h-b) 和 V + (a-h)。两者相加消去 h。
//! 见证点可不同，但状态盒、站位、单位必须共用。跨站位或有倾斜自由度时不组合。
use super::{Failure, MeasurementBudget, add};
use crate::Constraint;

#[derive(Clone, Copy)]
struct Bound {
    metres: [f64; 2],
    strict: bool,
}

// 只保存当前必经位置各方向上最紧的一项。所有数值均从本次几何复算取得。
#[derive(Default)]
pub(super) struct Bounds {
    rising: Option<Bound>,
    falling: Option<Bound>,
}

impl Bounds {
    pub(super) fn include(&mut self, constraint: Constraint, metres: [f64; 2]) {
        let (slot, strict) = match constraint {
            Constraint::Ground(_) => (&mut self.rising, true),
            Constraint::Compression(_) => (&mut self.rising, false),
            Constraint::Droop(_) => (&mut self.falling, false),
            Constraint::FrontDifference | Constraint::RearDifference => return,
        };
        if slot
            .is_none_or(|old| metres[1] < old.metres[1] || (metres[1] == old.metres[1] && strict))
        {
            *slot = Some(Bound { metres, strict });
        }
    }

    pub(super) fn excludes(
        &self,
        lift: [f64; 2],
        budget: &mut MeasurementBudget<'_>,
    ) -> Result<bool, Failure> {
        let (Some(up), Some(down)) = (self.rising, self.falling) else {
            return Ok(false);
        };
        budget.charge()?;
        let pair = [up, down];
        Ok(verify(pair, lift, pair.map(Term::unit)))
    }
}

// 用同一见证点的下界作常数项，余项必须包住求界误差及整盒变化。只接受
// 两个相同的正权重，约掉公因子后按单位权重复算。其余组合交给原有分支求界。
#[derive(Clone, Copy)]
struct Term {
    weight: i32,
    remainder_m: f64,
}

impl Term {
    fn unit(bound: Bound) -> Self {
        let [lo, hi] = bound.metres;
        Self {
            weight: 1,
            remainder_m: add(hi, -lo)[1],
        }
    }
}

fn verify(pair: [Bound; 2], [a, b]: [f64; 2], terms: [Term; 2]) -> bool {
    if !a.is_finite()
        || !b.is_finite()
        || a >= b
        || terms[0].weight <= 0
        || terms[0].weight != terms[1].weight
    {
        return false;
    }
    let mut total = 0.;
    for ((bound, term), shift) in pair.into_iter().zip(terms).zip([-b, a]) {
        let [lo, hi] = bound.metres;
        if !lo.is_finite()
            || !hi.is_finite()
            || lo > hi
            || !term.remainder_m.is_finite()
            || term.remainder_m < add(hi, -lo)[1]
        {
            return false;
        }
        let upper = add(lo, term.remainder_m)[1];
        total = add(total, add(upper, shift)[1])[1];
    }
    total.is_finite() && (total < 0. || (total == 0. && pair[0].strict))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn weights_cancellation_roundoff_and_strictness_are_rechecked() {
        // 精确二进制端点。上下两界相接，只有严格约束能排除取等。
        let mut pair = [Bound {
            metres: [-0.25, 0.5],
            strict: false,
        }; 2];
        let terms = pair.map(Term::unit);
        let range = [-0.5, 0.5];
        assert!(!verify(pair, range, terms));
        pair[0].strict = true;
        assert!(verify(pair, range, terms));
        for weights in [[-1, -1], [0, 0], [-1, 1], [1, 2]] {
            let forged = weights.map(|weight| Term { weight, ..terms[0] });
            assert!(!verify(pair, range, forged));
        }
        for i in 0..2 {
            for remainder_m in [0., 0.75_f64.next_down(), f64::NAN, f64::INFINITY] {
                let mut forged = terms;
                forged[i].remainder_m = remainder_m;
                assert!(!verify(pair, range, forged));
            }
        }
        assert!(!verify(pair, [-0.5, 0.5_f64.next_down()], terms));
        pair[0].strict = false;
        assert!(verify(pair, [-0.5, 0.51], terms));
    }
}
