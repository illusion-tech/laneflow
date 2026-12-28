//! 信号灯：每条有信号的进口车道一个灯头，装在对面的灯架上，朝向来车。
use bevy_math::Vec3;

use super::{
    plan::{Arm, Junction, Plan},
    roads::{Roads, WALK},
    surface::Surface,
};

const BEAM_Y: f32 = 6.5;
const HEAD_Y: f32 = 5.4;
/// 灯架横杆与灯箱的半厚度（米）。
const THIN: f32 = 0.08;
/// 同一车道受两个信号组控制时，两个灯头的间隔（米）。
const TWIN_GAP: f32 = 1.1;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Head {
    pub at: Vec3,
    /// 灯面朝向。
    pub facing: Vec3,
    pub group: u32,
    /// 受它控制的车道。
    pub lane: usize,
}

#[derive(Debug, Default)]
pub(crate) struct Signals {
    pub poles: Surface,
    pub heads: Vec<Head>,
}

pub(crate) fn build(plan: &Plan, roads: &Roads, width: f32) -> Signals {
    let mut signals = Signals::default();
    for (junction, outline) in plan.junctions.iter().zip(&roads.outlines) {
        for arm in &junction.arms {
            signals.mast(junction, arm, outline, width * 0.5);
        }
    }
    signals
}

impl Signals {
    fn mast(&mut self, junction: &Junction, arm: &Arm, outline: &[Vec3], half: f32) {
        let signalled: Vec<_> = arm
            .entries()
            .filter(|mouth| !mouth.signals.is_empty())
            .collect();
        let (Some(first), Some(last)) = (signalled.first(), signalled.last()) else {
            return;
        };
        // 沿来车方向到路口对面。
        let (low, high) = (first.lateral - half, last.lateral + half);
        let across = outline.iter().filter(|point| {
            let lateral = point.dot(arm.right);
            lateral > low - 0.5 && lateral < high + 0.5
        });
        let end = across
            .map(|point| point.dot(arm.out))
            .fold(f32::MAX, f32::min);
        let has_road = junction
            .arms
            .iter()
            .any(|other| other.out.dot(arm.out) < -0.7);
        let along = if has_road { end + 0.9 } else { end - 1.2 };
        // 灯杆立在来车一侧的路边。
        let [near, far] = arm.corners(half).map(|corner| corner.dot(arm.right));
        let (outer, inner) = if (low - near).abs() < (high - far).abs() {
            (near - WALK * 0.3, last.lateral)
        } else {
            (far + WALK * 0.3, first.lateral)
        };
        let place = |lateral: f32, y: f32| {
            arm.right * lateral + arm.out * along + Vec3::Y * (first.at.y + y)
        };
        let (right, out) = (arm.right, arm.out);
        self.poles
            .block(place(outer, 0.0), right * 0.12, out * 0.12, BEAM_Y + THIN);
        let reach = (outer - inner).abs() * 0.5 + 0.4;
        self.poles.block(
            place((outer + inner) * 0.5, BEAM_Y - THIN),
            right * reach,
            out * THIN,
            THIN * 2.0,
        );
        for mouth in signalled {
            let middle = (mouth.signals.len() - 1) as f32 * 0.5;
            for (index, &group) in mouth.signals.iter().enumerate() {
                let lateral = mouth.lateral + (index as f32 - middle) * TWIN_GAP;
                let at = place(lateral, HEAD_Y);
                self.poles
                    .block(at - Vec3::Y * 0.88, right * 0.31, out * 0.15, 1.76);
                self.heads.push(Head {
                    at: at + out * 0.17,
                    facing: out,
                    group,
                    lane: mouth.lane,
                });
            }
        }
    }
}
