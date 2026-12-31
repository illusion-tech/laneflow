//! 只给跨包试验使用。后轴与参考线保持固定横向距离时，按同一条曲线约束轮位与投影点。
use super::interval::Interval as I;
use super::surface::Patch;
use super::{Candidate, Coverage, Failure, Pose, RearAxleTrace, Work, footprint};

const N: fn(f64) -> I = I::point;

#[derive(Clone, Copy)]
pub(super) struct Bound {
    offset: f64,
    curvature: f64,
    position: f64,
    direction: f64,
}

impl Bound {
    pub fn bind(c: &Candidate<'_, '_>, work: &mut Work) -> Result<Option<Self>, Failure> {
        let RearAxleTrace::Corridor(t) = c.query.trace else {
            return Ok(None);
        };
        if t.from_m != t.to_m || t.from_m[0] != t.from_m[1] {
            return Ok(None);
        }
        let mut out = Self {
            offset: t.from_m[0].abs(),
            curvature: 0.,
            position: 0.,
            direction: 0.,
        };
        for row in c.surface.rows {
            work.charge()?;
            let patch = Patch::new(row);
            out.position = out.position.max(f64::from(row.derivative_errors[0]));
            // 每行四层，得到 16 个闭区间。这里求整个窗口的界，不随候选分段重置。
            if !out.enclose(
                &patch,
                f64::from(row.derivative_errors[1]),
                I::UNIT,
                4,
                work,
            )? {
                return Ok(None);
            }
        }
        // (C+eL)′=(1−eκ)C′。不能证明前向时不能假定车头仍平行于参考线。
        let along = I::ONE - N(out.offset) * N(out.curvature);
        Ok((along.finite() && along.lo > 0.).then_some(out))
    }

    // 每个二分子区间均先扣费。从闭区间多项式取界，不用端点或中点采样代替。
    fn enclose(
        &mut self,
        patch: &Patch<'_>,
        error: f64,
        t: I,
        depth: u8,
        work: &mut Work,
    ) -> Result<bool, Failure> {
        work.charge()?;
        if depth != 0 {
            let mid = t.lo.midpoint(t.hi);
            return Ok(
                self.enclose(patch, error, I { lo: t.lo, hi: mid }, depth - 1, work)?
                    && self.enclose(patch, error, I { lo: mid, hi: t.hi }, depth - 1, work)?,
            );
        }
        let [vx, _, vz] = patch.derivative(t, 1);
        let [ax, _, az] = patch.derivative(t, 2);
        let speed2 = vx.square() + vz.square();
        // |κ| ≤ |C″| / |C′|²。两条曲线的速度都在带误差的区间内。
        // |v−w|² = (|v|−|w|)² + |v|·|w|·|T(v)−T(w)|²。
        let k = (ax.square() + az.square()).sqrt() / speed2;
        let direction = N(error) / speed2.sqrt();
        if speed2.lo <= 0. || !speed2.finite() || !k.finite() || !direction.finite() {
            return Ok(false);
        }
        self.curvature = self.curvature.max(k.hi);
        self.direction = self.direction.max(direction.hi);
        Ok(true)
    }

    // 对固定的点，横距变化不超过 K 乘到中心线的距离平方变化的一半。
    // 取正根的有理化形式，直线也适用。只可证明覆盖，不提供越界见证。
    fn lateral(self, longitudinal: I, transverse: I) -> Option<I> {
        let k = N(self.curvature);
        let j = N(2.) * transverse + k * (longitudinal.square() + transverse.square());
        let radicand = I::ONE + k * j;
        let d = j / (I::ONE + radicand.sqrt());
        (radicand.finite() && d.finite()).then(|| (-d).hull(d))
    }

    pub fn covers(
        self,
        c: &Candidate<'_, '_>,
        pose: &Pose,
        work: &mut Work,
    ) -> Result<bool, Failure> {
        let axle = c.query.axles;
        let ell = N(axle.wheelbase_m);
        let b = N(axle.half_track_m);
        // 一次投影包住本段四轮。此时尚未使用曲率界，故可用所得横距扩张区域。
        let [x, _, z] = pose.point(I::ZERO.hull(ell), (-b).hull(b), I::ZERO);
        let area = [x, z];
        if !area.into_iter().all(I::finite) {
            return Ok(false);
        }
        let p = match c.surface.project(area, work) {
            Ok(hit) => hit,
            Err(Failure::Projection) => return Ok(false),
            Err(e) => return Err(e),
        };
        // 将带误差截面上的轮位移到发布法向的同一横距处。在扩大区域再次证明
        // 投影唯一，保证名义曲线上的切向残差到根之前不变号（设计 §6.2）。
        let shift = N(self.position) + p.lateral.abs() * N(self.direction);
        let expanded = area.map(|x| x.with_error(shift.hi));
        if !expanded.into_iter().all(I::finite) {
            return Ok(false);
        }
        if let Err(e) = c.surface.project(expanded, work) {
            return match e {
                Failure::Projection => Ok(false),
                _ => Err(e),
            };
        }
        let mut wheels = [p; 4];
        let shear = pose.longitudinal_shift();
        for (wheel, a) in wheels.iter_mut().zip([ell, ell, I::ZERO, I::ZERO]) {
            work.charge()?;
            // 后轴处另计位置、方向误差。转到反向坐标后两个分量的绝对界不变。
            let transverse = b + N(self.offset);
            let error = shift + N(self.position) + (a + transverse) * N(self.direction);
            let Some(lateral) = self.lateral(a + shear + error, transverse + error) else {
                return Ok(false);
            };
            let Some(tighter) = wheel.lateral.intersect(lateral) else {
                return Ok(false);
            };
            wheel.lateral = tighter;
        }
        let fractions = wheels.map(|w| (w.station - c.origin) / c.length);
        Ok(matches!(
            footprint::classify(c.network, c.query, fractions, wheels, work)?,
            Coverage::Inside
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_with_exact_outer_wheel_on_a_line_and_circle() {
        let bound = |curvature| Bound {
            offset: 0.,
            curvature,
            position: 0.,
            direction: 0.,
        };
        let at = |k| bound(k).lateral(N(6.), N(1.)).unwrap();
        assert!((1.0..1.0 + 1e-14).contains(&at(0.).hi));
        // 圆弧为等号情形。直接对比 25²+6²，避免在平方根与半径相减时丢失精度。
        let d = at((1. / 24_f64).next_up());
        assert!(d.hi < 1.71 && d.lo == -d.hi);
        assert!(d.hi.mul_add(d.hi, 48_f64.mul_add(d.hi, -85.)) >= 0.);
        assert!(bound(f64::MAX).lateral(N(6.), N(1.)).is_none());
    }
}
