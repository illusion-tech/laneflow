//! 信号灯：每道受信号控制的停止线都有灯头，装在路口对面的灯架上，朝向来车。
use std::{cmp::Reverse, collections::BTreeSet};

use bevy_math::Vec3;

use super::{
    line,
    plan::{Arm, Go, Junction, Lamp, Lane, Plan, Turn},
    roads::{Roads, WALK},
    surface::Surface,
};

const BEAM_Y: f32 = 6.5;
const HEAD_Y: f32 = 5.4;
/// 灯箱与指路牌的半宽、灯箱的半高（米）。
const HALF_WIDTH: f32 = 0.31;
const HALF_HEIGHT: f32 = 0.88;
/// 灯架横杆与灯箱的半厚度（米）。
const THIN: f32 = 0.08;
/// 相邻两个灯头至少隔开这么远（米）。
const GAP: f32 = 1.1;

#[derive(Clone, Debug)]
pub(crate) struct Head {
    pub at: Vec3,
    /// 灯面朝向。
    pub facing: Vec3,
    pub group: u32,
    /// 它管的停止线在哪些车道的末端。
    pub stops: BTreeSet<usize>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Signals {
    pub poles: Surface,
    /// 指路牌上的箭头。
    pub marks: Surface,
    pub heads: Vec<Head>,
}

/// 灯头在横杆上的位置。
struct Slot {
    lateral: f32,
    group: u32,
    lamp: Lamp,
    /// 从同一条车道出发要看几盏灯时，灯下挂一块牌，写明这一盏管哪里。
    has_sign: bool,
}

pub(crate) fn build(plan: &Plan, roads: &Roads, width: f32) -> Signals {
    let mut signals = Signals::default();
    for (junction, outline) in plan.junctions.iter().zip(&roads.outlines) {
        for arm in &junction.arms {
            let slots = slots(arm, &plan.lanes);
            signals.mast(junction, arm, &slots, outline, width * 0.5);
        }
    }
    signals
}

/// 进口的灯头正对车道；等待区尽头的正对那道停止线，在进口车道靠路口中间的一侧。
fn slots(arm: &Arm, lanes: &[Lane]) -> Vec<Slot> {
    let mut slots: Vec<Slot> = Vec::new();
    for mouth in arm.entries() {
        let mut own: Vec<_> = mouth.signals.iter().collect();
        own.retain(|((stop, _), _)| *stop == mouth.lane);
        // 管左转的在左边。
        own.sort_by_key(|(_, lamp)| Reverse(&lamp.goes));
        let middle = own.len().saturating_sub(1) as f32 * 0.5;
        for (index, (&(_, group), lamp)) in own.into_iter().enumerate() {
            slots.push(Slot {
                lateral: mouth.lateral + (index as f32 - middle) * GAP,
                group,
                lamp: lamp.clone(),
                has_sign: mouth.signals.len() > 1,
            });
        }
    }
    for mouth in arm.entries() {
        for (&(lane, group), lamp) in &mouth.signals {
            if lane == mouth.lane {
                continue;
            }
            let is_placed =
                |slot: &&mut Slot| slot.group == group && slot.lamp.stops.contains(&lane);
            if let Some(slot) = slots.iter_mut().find(is_placed) {
                slot.lamp.stops.extend(&lamp.stops);
                slot.lamp.goes.extend(&lamp.goes);
                continue;
            }
            let stop = &lanes[lane].line;
            let mut lateral = stop[stop.len() - 1].dot(arm.right);
            let aside = (lateral - mouth.lateral).signum();
            while slots
                .iter()
                .any(|slot| (slot.lateral - lateral).abs() < GAP)
            {
                lateral += aside * 0.1;
            }
            slots.push(Slot {
                lateral,
                group,
                lamp: lamp.clone(),
                has_sign: mouth.signals.len() > 1,
            });
        }
    }
    slots
}

impl Signals {
    fn mast(
        &mut self,
        junction: &Junction,
        arm: &Arm,
        slots: &[Slot],
        outline: &[Vec3],
        half: f32,
    ) {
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
        let laterals = slots.iter().map(|slot| slot.lateral);
        let (outer, inner) = if (low - near).abs() < (high - far).abs() {
            (near - WALK * 0.3, laterals.fold(f32::MIN, f32::max))
        } else {
            (far + WALK * 0.3, laterals.fold(f32::MAX, f32::min))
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
        for slot in slots {
            let at = place(slot.lateral, HEAD_Y);
            let mut boxed = |middle: Vec3, half_height: f32| {
                let foot = middle - Vec3::Y * half_height;
                self.poles
                    .block(foot, right * HALF_WIDTH, out * 0.15, half_height * 2.0);
            };
            boxed(at, HALF_HEIGHT);
            if slot.has_sign {
                let middle = at - Vec3::Y * (HALF_HEIGHT + THIN + HALF_WIDTH);
                boxed(middle, HALF_WIDTH);
                self.sign(middle + out * 0.17, out, &slot.lamp.goes);
            }
            self.heads.push(Head {
                at: at + out * 0.17,
                facing: out,
                group: slot.group,
                stops: slot.lamp.stops.clone(),
            });
        }
    }

    /// 白色箭头，指放行之后的去向；只能开到等待区的，箭头前面有一道停止线。
    fn sign(&mut self, middle: Vec3, facing: Vec3, goes: &BTreeSet<Go>) {
        // 从车里看过去的右边。
        let right = line::right_of(-facing);
        let mut shape = |corners: &[[f32; 2]]| {
            let corners = corners.iter();
            let corners: Vec<_> = corners
                .map(|[x, y]| middle + right * *x + Vec3::Y * *y)
                .collect();
            self.marks.polygon(&corners, facing);
        };
        shape(&[[-0.03, -0.24], [0.03, -0.24], [0.03, 0.0], [-0.03, 0.0]]);
        for go in goes {
            let (x, y) = match go {
                Go::Turn(Turn::Left) => (-1.0, 0.0),
                Go::Turn(Turn::Right) => (1.0, 0.0),
                Go::Turn(Turn::Through) | Go::Wait => (0.0, 1.0),
            };
            let point = |along: f32, side: f32| [x * along + y * side, y * along + x.abs() * side];
            shape(&[
                point(-0.03, -0.03),
                point(-0.03, 0.03),
                point(0.08, 0.03),
                point(0.08, -0.03),
            ]);
            shape(&[point(0.06, -0.1), point(0.06, 0.1), point(0.22, 0.0)]);
            if *go == Go::Wait {
                shape(&[[-0.14, 0.23], [0.14, 0.23], [0.14, 0.27], [-0.14, 0.27]]);
            }
        }
    }
}
