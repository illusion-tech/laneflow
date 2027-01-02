//! 同一棵积分树同时证明整条预约和任意行程的反查，分段决策不依赖查询值。
use super::{Failure, I, nm};

/// 以三维速率平方之差除以速率之和。左右两段任意点对的平均间隔
/// 恒为 h/2，竖直分量只取平方值域，不对竖直速度作光滑性假定。
pub(super) fn mean_spread(h: I, v: [I; 3], rate: I, accel: [I; 2]) -> I {
    let horizontal = (v[0] * accel[0] + v[2] * accel[1]).abs();
    let vertical = v[1].square();
    let width = I::point(vertical.hi) - I::point(vertical.lo);
    let from_rate = I::point(rate.hi) - I::point(rate.lo);
    let from_squares = (horizontal * h + width) / (I::point(2.) * I::point(rate.lo));
    I::point(from_rate.hi.min(from_squares.hi))
}

pub(super) struct Reservation {
    target_nm: Option<u64>,
    reached: bool,
    offsets: Option<[u64; 2]>,
    // 所有已访问段的最大误差直径及最小允许直径，单位均为纳米。
    diameter: u64,
    allowance: u64,
}

impl Reservation {
    pub(super) fn new(target_nm: Option<u64>) -> Self {
        Self {
            target_nm,
            reached: false,
            offsets: None,
            diameter: 0,
            allowance: u64::MAX,
        }
    }

    /// C 连接两个累计行程界的整数中点。段内真实行程相对真实端点
    /// 插值的偏差为 h t(1-t) 乘以左右平均速率之差，故不超过 h Δv / 4。
    pub(super) fn segment(
        &mut self,
        span: [u64; 2],
        start: I,
        end: I,
        spread: I,
        tolerance_nm: u64,
    ) -> Result<(), Failure> {
        let [left, right] = span;
        let width = right - left;
        let [a, b] = nm(start)?;
        let [c, d] = nm(end)?;
        let first = a.midpoint(b);
        let last = c.midpoint(d);
        if first >= last || width == 0 {
            return Err(Failure::TravelResolution);
        }
        let deviation = nm(I::meters(width) * spread * I::point(0.25))?[1];
        let radius = (b - first)
            .max(d - last)
            .checked_add(deviation)
            .ok_or(Failure::TravelResolution)?;
        // 共同斜率下界跨分割点仍成立。给反解时两端向外取整各留一纳米。
        let budget = u128::from(tolerance_nm - 2) * u128::from(last - first) / u128::from(width);
        let allowance = self.allowance.min(budget.min(u128::from(u64::MAX)) as u64);
        let diameter = self
            .diameter
            .max(radius.checked_mul(2).ok_or(Failure::TravelResolution)?);
        if diameter > allowance {
            return Err(Failure::TravelResolution);
        }
        // 此前不改写前缀，细分时可从完全相同的端点继续。
        self.allowance = allowance;
        self.diameter = diameter;
        let Some(target) = self.target_nm else {
            return Ok(());
        };
        // 先裁到本段，再用整型有理数反解 |C - target| ≤ radius。
        let low = target.saturating_sub(radius).max(first);
        let high = target.saturating_add(radius).min(last);
        if low <= high {
            let scale = |x| u128::from(x - first) * u128::from(width);
            let rise = u128::from(last - first);
            let lo = left + (scale(low) / rise) as u64;
            let hi = left + scale(high).div_ceil(rise) as u64;
            self.offsets = Some([self.offsets.map_or(lo, |prev| prev[0]), hi]);
        }
        self.reached = target < c;
        Ok(())
    }

    pub(super) fn reached(&self) -> bool {
        self.reached
    }

    pub(super) fn resolve(
        &self,
        length: u64,
        distance: [u64; 2],
    ) -> Result<([u64; 2], [u64; 2]), Failure> {
        let [low, high] = distance;
        let Some(d) = self.target_nm.filter(|&d| d <= high) else {
            return Ok(([length; 2], distance));
        };
        let [first, last] = self.offsets.ok_or(Failure::TravelResolution)?;
        // 全长下界已不大于请求时，保留可能已到终点的解及尚在曲线内的解。
        if d >= low {
            Ok(([first, length], [low, d]))
        } else {
            Ok(([first, last], [d; 2]))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adjacent_cells_and_a_possible_endpoint_keep_both_sides_of_the_root() {
        // 共用端点的累计行程有 0.2 mm 不确定度，真解可在前一段也可在后一段。
        let join = I::meters(9_900_000).hull(I::meters(10_100_000));
        let last = I::meters(19_900_000).hull(I::meters(20_100_000));
        for target in [10_000_000, 20_000_000, 20_200_000] {
            let mut proof = Reservation::new(Some(target));
            proof
                .segment([0, 10_000_000], I::ZERO, join, I::ZERO, 1_000_000)
                .unwrap();
            assert!(!proof.reached());
            proof
                .segment([10_000_000, 20_000_000], join, last, I::ZERO, 1_000_000)
                .unwrap();
            let distance = nm(last).unwrap();
            let ([lo, hi], range) = proof.resolve(20_000_000, distance).unwrap();
            assert!(hi - lo <= 1_000_000);
            if target == 10_000_000 {
                assert!(lo <= 9_900_000 && hi >= 10_100_000);
                assert_eq!(range, [target; 2]);
            } else if target == 20_000_000 {
                assert!(lo <= 19_900_000);
                assert_eq!(hi, 20_000_000);
                assert_eq!(range, [distance[0], target]);
            } else {
                assert_eq!([lo, hi], [20_000_000; 2]);
                assert_eq!(range, distance);
            }
        }
    }

    #[test]
    fn a_later_small_slope_must_also_cover_the_earlier_error() {
        let mut proof = Reservation::new(None);
        let joint = I::meters(10_000_000);
        // 第一段误差直径约 0.5 mm，第二段斜率仅 1/4。只按段内斜率检查会漏过。
        proof
            .segment([0, 10_000_000], I::ZERO, joint, I::point(0.1), 1_000_000)
            .unwrap();
        let rejected = proof.segment(
            [10_000_000, 20_000_000],
            joint,
            I::meters(12_500_000),
            I::ZERO,
            1_000_000,
        );
        assert_eq!(rejected, Err(Failure::TravelResolution));
    }
}
