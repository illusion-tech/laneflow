//! 供双内边和单边回转共用的固定端向短弦连接。
use super::*;
use source_turn::{bearing, wrapped};
#[derive(Clone, Copy)]
pub(super) struct Ramp {
    pub(super) step: f64,
    pub(super) length: f64,
}

impl Ramp {
    pub(super) fn leg(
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
                    ends[side] = add(
                        ends[side],
                        scale([last[side].cos(), 0., last[side].sin()], length),
                    );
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
