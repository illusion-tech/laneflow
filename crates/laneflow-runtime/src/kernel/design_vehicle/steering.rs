//! 以世界绑定的车型复核整段曲率区间。两侧和两个转向的最坏界互为镜像，
//! 故用正半轮距的内轮一次覆盖两侧。相同界按车轮顺序报告前左。

use laneflow_static_contract::{BorrowedSteering, RoadVehicleGeometry};
use laneflow_static_network::vehicle::{SteeringConstraint, Wheel};

/// 借道转向判据未证。向前滚动比较半轮距和半径（毫米，须严格小于），
/// 转角比较正切值，速率比较弧度每秒。浮点序列保留原始位，便于精确复核。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BorrowedSteeringViolation {
    /// 同界时首个失败的车轮。
    pub wheel: Wheel,
    /// 失败的检查项。
    pub constraint: SteeringConstraint,
    required_bits: u64,
    allowed_bits: u64,
}

impl BorrowedSteeringViolation {
    fn new(constraint: SteeringConstraint, required: f64, allowed: f64) -> Self {
        Self {
            wheel: Wheel::FrontLeft,
            constraint,
            required_bits: required.to_bits(),
            allowed_bits: allowed.to_bits(),
        }
    }

    /// 所需值的上界。无法用有限值证明时为正无穷。
    #[must_use]
    pub const fn required(self) -> f64 {
        f64::from_bits(self.required_bits)
    }

    /// 允许值的下界。
    #[must_use]
    pub const fn allowed(self) -> f64 {
        f64::from_bits(self.allowed_bits)
    }
}

impl core::fmt::Display for BorrowedSteeringViolation {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let item = match self.constraint {
            SteeringConstraint::Forward => "向前滚动（半轮距须小于半径，毫米）",
            SteeringConstraint::Angle => "转角正切值",
            SteeringConstraint::Rate => "转向角速率（弧度每秒）",
            SteeringConstraint::Jump => "接缝转角连续性",
        };
        write!(
            f,
            "{:?} {item} 所需上界 {}，允许下界 {}",
            self.wheel,
            self.required(),
            self.allowed()
        )
    }
}

// 仅对非负量做乘除。精确的乘法保留等号；结果过小、乘积残差可能下溢时向外扩。
// 加减只在构造二次式时保留可精确表示的和与差。
#[derive(Clone, Copy)]
struct Bound {
    lo: f64,
    hi: f64,
}

fn multiply(a: f64, b: f64, upper: bool) -> f64 {
    let p = a * b;
    if a == 0.
        || b == 0.
        || (p.is_finite() && p >= 4. * f64::MIN_POSITIVE / f64::EPSILON && a.mul_add(b, -p) == 0.)
    {
        return p;
    }
    if upper {
        p.next_up()
    } else {
        p.next_down().max(0.)
    }
}

fn sum(a: f64, b: f64, upper: bool) -> f64 {
    let value = a + b;
    let virtual_b = value - a;
    let residual = (a - (value - virtual_b)) + (b - virtual_b);
    if residual == 0. {
        value
    } else if upper {
        value.next_up()
    } else {
        value.next_down()
    }
}

impl Bound {
    fn exact(value: f64) -> Self {
        Self {
            lo: value,
            hi: value,
        }
    }

    fn times(self, rhs: Self) -> Self {
        Self {
            lo: multiply(self.lo, rhs.lo, false),
            hi: multiply(self.hi, rhs.hi, true),
        }
    }

    fn plus(self, rhs: Self) -> Self {
        Self {
            lo: sum(self.lo, rhs.lo, false),
            hi: sum(self.hi, rhs.hi, true),
        }
    }

    fn minus(self, rhs: Self) -> Self {
        Self {
            lo: sum(self.lo, -rhs.hi, false),
            hi: sum(self.hi, -rhs.lo, true),
        }
    }

    fn square(self) -> Self {
        self.times(self)
    }
}

// 在 [0,π/2) 上，sin 的 19 次部分和为下界，cos 的 20 次部分和为上界。
// 比较正切只需一个下界，避免由平台三角函数决定绑定结果。
fn tangent_lower(angle: f64) -> f64 {
    if angle == 0. {
        return 0.;
    }
    let x = Bound::exact(angle);
    let square = x.square();
    let series = |mut term: Bound, odd: u32| {
        let mut total = term;
        for k in 1..=(10 - odd) {
            let i = 2 * k + odd;
            let divisor = f64::from(i * (i - 1));
            let numerator = term.times(square);
            term = Bound {
                lo: (numerator.lo / divisor).next_down().max(0.),
                hi: (numerator.hi / divisor).next_up(),
            };
            total = if k % 2 == 0 {
                total.plus(term)
            } else {
                total.minus(term)
            };
        }
        total
    };
    let sin = series(x, 1);
    let cos = series(Bound::exact(1.), 0);
    (sin.lo / cos.hi).next_down().max(0.)
}

pub(super) fn check(
    g: RoadVehicleGeometry,
    length_mm: u32,
    proof: BorrowedSteering,
) -> Result<(), BorrowedSteeringViolation> {
    use SteeringConstraint::{Angle, Forward, Rate};
    if g.validate(length_mm).is_err() || proof.validate().is_err() {
        return Err(BorrowedSteeringViolation::new(Forward, f64::INFINITY, 0.));
    }
    if proof.is_straight() {
        return Ok(()); // 已核实明确的全程直线编码。
    }

    let ell = Bound::exact(f64::from(g.wheelbase_mm));
    let b = Bound::exact(f64::from(g.track_width_mm) / 2.);
    let radius = Bound::exact(proof.minimum_rear_radius_m).times(Bound::exact(1_000.));
    let inner = radius.minus(b);
    if !radius.hi.is_finite() {
        return Err(BorrowedSteeringViolation::new(
            Forward,
            f64::INFINITY,
            radius.lo,
        ));
    }
    if inner.lo <= 0. {
        return Err(BorrowedSteeringViolation::new(Forward, b.hi, radius.lo));
    }
    let needed = (ell.hi / inner.lo).next_up();
    let available = tangent_lower(f64::from(g.max_steering_angle_rad));
    if !needed.is_finite() || needed > available {
        return Err(BorrowedSteeringViolation::new(Angle, needed, available));
    }
    if proof.maximum_curvature_rate_per_m2 == 0. {
        return Ok(());
    }

    // 分母极小值在 b/(b²+ℓ²) 截入曲率区间的位置。无法证实极小点在区间外时，
    // 用整个抛物线的最小值。令分母为 d/n，交叉相乘，避免等号被除法舍入破坏。
    let ell2 = ell.square();
    let total = b.square().plus(ell2);
    let (d, n) = if b.times(radius).lo > total.hi {
        (inner.square().plus(ell2), radius.square())
    } else {
        (ell2, total)
    };
    let required = ell
        .times(Bound::exact(f64::from(proof.verified_speed_mm_s)))
        .times(Bound::exact(proof.maximum_curvature_rate_per_m2))
        .times(n);
    let scale = d.times(Bound::exact(1_000_000.));
    let limit = f64::from(g.max_steering_rate_rad_s);
    let allowed = scale.times(Bound::exact(limit));
    if !required.hi.is_finite()
        || !allowed.hi.is_finite()
        || !scale.hi.is_finite()
        || scale.lo <= 0.
        || required.hi > allowed.lo
    {
        let upper = if required.hi.is_finite() && scale.lo > 0. {
            (required.hi / scale.lo).next_up()
        } else {
            f64::INFINITY
        };
        return Err(BorrowedSteeringViolation::new(Rate, upper, limit));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAR: RoadVehicleGeometry = RoadVehicleGeometry {
        wheelbase_mm: 6_000,
        track_width_mm: 2_000,
        reference_height_mm: 0,
        rear_overhang_mm: 900,
        width_mm: 2_500,
        bottom_height_mm: 0,
        top_height_mm: 3_000,
        max_steering_angle_rad: 0.6,
        max_steering_rate_rad_s: 0.020,
    };
    const TURN: BorrowedSteering = BorrowedSteering {
        minimum_rear_radius_m: 10.,
        maximum_curvature_rate_per_m2: 0.,
        verified_speed_mm_s: 1_000,
    };

    #[test]
    fn same_body_can_fail_angle_forward_or_rate_at_the_interior_minimum() {
        check(CAR, 9_000, TURN).unwrap();
        let limited = RoadVehicleGeometry {
            max_steering_angle_rad: 0.5,
            ..CAR
        };
        let angle = check(limited, 9_000, TURN).unwrap_err();
        assert_eq!(
            (angle.wheel, angle.constraint),
            (Wheel::FrontLeft, SteeringConstraint::Angle)
        );
        assert!(angle.required() > angle.allowed());
        let tight = BorrowedSteering {
            minimum_rear_radius_m: 1.,
            ..TURN
        };
        assert_eq!(
            check(CAR, 9_000, tight).unwrap_err().constraint,
            SteeringConstraint::Forward
        );
        let curve = BorrowedSteering {
            maximum_curvature_rate_per_m2: 0.0033,
            ..TURN
        };
        let rate = check(CAR, 9_000, curve).unwrap_err();
        assert_eq!(rate.constraint, SteeringConstraint::Rate);
        assert!((0.02035..0.020350000001).contains(&rate.required()));
    }

    #[test]
    fn endpoint_rate_uses_the_verified_speed_and_handles_a_straight_path() {
        let car = RoadVehicleGeometry {
            wheelbase_mm: 2_600,
            track_width_mm: 1_600,
            ..CAR
        };
        let slow = BorrowedSteering {
            minimum_rear_radius_m: 80.,
            maximum_curvature_rate_per_m2: 1. / 2_560.,
            verified_speed_mm_s: 19_000,
        };
        check(car, 4_500, slow).unwrap();
        let fast = BorrowedSteering {
            verified_speed_mm_s: 20_000,
            ..slow
        };
        assert_eq!(
            check(car, 4_500, fast).unwrap_err().constraint,
            SteeringConstraint::Rate
        );
        let straight = BorrowedSteering {
            minimum_rear_radius_m: 0.,
            ..TURN
        };
        let rigid = RoadVehicleGeometry {
            max_steering_angle_rad: 0.,
            max_steering_rate_rad_s: 0.,
            ..car
        };
        check(rigid, 4_500, straight).unwrap();
        assert!(check(rigid, 4_500, TURN).is_err());
    }

    #[test]
    fn exact_rate_equality_passes_but_overflow_and_any_excess_fail_closed() {
        let car = RoadVehicleGeometry {
            wheelbase_mm: 1_000,
            max_steering_angle_rad: 0.9,
            max_steering_rate_rad_s: 0.5,
            ..CAR
        };
        let exact = BorrowedSteering {
            minimum_rear_radius_m: 2.,
            maximum_curvature_rate_per_m2: 0.25,
            ..TURN
        };
        check(car, 4_500, exact).unwrap();
        for rate in [0.25_f64.next_up(), f64::MAX] {
            let proof = BorrowedSteering {
                maximum_curvature_rate_per_m2: rate,
                ..exact
            };
            assert_eq!(
                check(car, 4_500, proof).unwrap_err().constraint,
                SteeringConstraint::Rate
            );
        }
        assert!(
            check(
                car,
                4_500,
                BorrowedSteering {
                    minimum_rear_radius_m: f64::MAX,
                    ..TURN
                }
            )
            .is_err()
        );
    }
}
