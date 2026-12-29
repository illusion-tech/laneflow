//! 借道机动的规范转向条件。字段合法不授予路径准入或来源信任。

use crate::{MAX_SPEED_MM_S, MIN_SPEED_MM_S};

/// 对整条路径和全部适用车体成立的工具验证结果。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BorrowedSteering {
    /// 后轴最小半径下界，米。仅经明确验证的全程直线用正零。
    pub minimum_rear_radius_m: f64,
    /// 沿后轴行程的绝对曲率变化率上界，单位为米的负二次方。
    pub maximum_curvature_rate_per_m2: f64,
    /// 已按此值重新验证过的规范限速，毫米每秒。
    pub verified_speed_mm_s: u32,
}

/// 借道标记和转向字段的首项编码错误。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BorrowedSteeringError {
    /// 未知借道标记。
    Borrowed,
    /// 普通路径出现字段，或借道路径缺少字段。
    Presence,
    /// 直线标记未知或与曲率条件不一致。
    Straight,
    /// 半径不是正的有限值或约定的直线编码。
    Radius,
    /// 变化率不是非负的有限规范值。
    CurvatureRate,
    /// 限速越出规范速度范围。
    Speed,
}

impl BorrowedSteering {
    /// 按 LFCA 的字段顺序核对路径声明。仅普通路径返回 `None`。
    ///
    /// # Errors
    /// 标记未知、字段出现组合错误、数值非法或直线编码不符时拒绝。
    pub fn decode(
        borrowed: u8,
        radius: Option<f64>,
        rate: Option<f64>,
        speed: Option<u32>,
        straight: Option<u8>,
    ) -> Result<Option<Self>, BorrowedSteeringError> {
        use BorrowedSteeringError as Error;
        match (borrowed, radius, rate, speed, straight) {
            (0, None, None, None, None) => Ok(None),
            (1, Some(r), Some(g), Some(v), Some(flag)) => {
                let conditions = Self {
                    minimum_rear_radius_m: r,
                    maximum_curvature_rate_per_m2: g,
                    verified_speed_mm_s: v,
                };
                conditions.validate()?;
                if flag != u8::from(conditions.is_straight()) {
                    return Err(Error::Straight);
                }
                Ok(Some(conditions))
            }
            (0 | 1, ..) => Err(Error::Presence),
            _ => Err(Error::Borrowed),
        }
    }

    /// 检查三项数值。直线的曲率及其变化率均确切为零。
    ///
    /// # Errors
    /// 拒绝非有限数、负零、无效直线组合及越界限速。
    pub fn validate(self) -> Result<(), BorrowedSteeringError> {
        use BorrowedSteeringError as Error;
        let radius = self.minimum_rear_radius_m;
        let rate = self.maximum_curvature_rate_per_m2;
        if !radius.is_finite() || radius.is_sign_negative() {
            return Err(Error::Radius);
        }
        if !rate.is_finite() || rate.is_sign_negative() {
            return Err(Error::CurvatureRate);
        }
        if radius == 0.0 && rate != 0.0 {
            return Err(Error::Straight);
        }
        if !(MIN_SPEED_MM_S..=MAX_SPEED_MM_S).contains(&self.verified_speed_mm_s) {
            return Err(Error::Speed);
        }
        Ok(())
    }

    /// 已核验的转向条件是否采用全程直线编码。
    #[must_use]
    pub const fn is_straight(self) -> bool {
        self.minimum_rear_radius_m.to_bits() == 0
            && self.maximum_curvature_rate_per_m2.to_bits() == 0
    }
}

#[cfg(test)]
mod tests {
    use super::{BorrowedSteering as Steering, BorrowedSteeringError as Error, MAX_SPEED_MM_S};

    #[test]
    fn presence_is_atomic_and_an_explicit_straight_is_not_an_absent_turn() {
        for mask in 0_u8..16 {
            let decode = |tag| {
                Steering::decode(
                    tag,
                    (mask & 1 != 0).then_some(0.0),
                    (mask & 2 != 0).then_some(0.0),
                    (mask & 4 != 0).then_some(1),
                    (mask & 8 != 0).then_some(1),
                )
            };
            assert_eq!(decode(0).is_ok(), mask == 0);
            assert_eq!(decode(1).is_ok(), mask == 15);
            assert_eq!(decode(2), Err(Error::Borrowed));
        }
        let straight = Steering::decode(1, Some(0.0), Some(0.0), Some(1), Some(1))
            .unwrap()
            .unwrap();
        assert!(straight.is_straight());
    }

    #[test]
    fn straight_flag_has_one_encoding_and_limits_are_canonical() {
        let decode = |r, g, v, flag| Steering::decode(1, Some(r), Some(g), Some(v), Some(flag));
        assert!(
            !decode(3.5, 0.0, MAX_SPEED_MM_S, 0)
                .unwrap()
                .unwrap()
                .is_straight()
        );
        for invalid in [-0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(decode(invalid, 0.0, 1, 0), Err(Error::Radius));
            assert_eq!(decode(3.5, invalid, 1, 0), Err(Error::CurvatureRate));
        }
        assert_eq!(decode(0.0, 0.0, 1, 0), Err(Error::Straight));
        assert_eq!(decode(0.0, 1.0, 1, 1), Err(Error::Straight));
        assert_eq!(decode(2.0, 0.0, 1, 1), Err(Error::Straight));
        assert_eq!(decode(0.0, 0.0, 1, 2), Err(Error::Straight));
        assert_eq!(decode(2.0, 0.0, 0, 0), Err(Error::Speed));
        assert_eq!(decode(2.0, 0.0, MAX_SPEED_MM_S + 1, 0), Err(Error::Speed));
    }
}
