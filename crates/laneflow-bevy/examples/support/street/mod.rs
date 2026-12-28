//! 示例共用的街景画法：只读共享路网修订，由车道中心线与机动路径得出路面、路缘、
//! 标线和信号灯，不认识任何具体场景。
//!
//! 这里只做几何计算，无窗口测试直接检查结果；交给渲染器的部分在 `stage`。
// 窗口程序与测试各用其中一部分。
#![allow(dead_code)]

pub(super) mod city;
pub(super) mod line;
pub(super) mod plan;
pub(super) mod roads;
pub(super) mod signals;
pub(super) mod surface;

use bevy_math::{Vec2, Vec3};
use laneflow_static_network::SharedNetworkRevision;

/// 一张路网的全部街景。
pub(super) struct Street {
    pub plan: plan::Plan,
    pub roads: roads::Roads,
    pub signals: signals::Signals,
    pub city: city::City,
    /// 路面与人行道在水平面上的范围。
    pub low: Vec2,
    pub high: Vec2,
}

impl Street {
    pub fn read(revision: &SharedNetworkRevision, lane_width: f32) -> Result<Self, String> {
        let plan = plan::Plan::read(revision)?;
        let roads = roads::build(&plan, lane_width);
        let signals = signals::build(&plan, &roads, lane_width);
        let ground = |point: &Vec3| Vec2::new(point.x, point.z);
        let covered = || {
            let surfaces = [&roads.asphalt, &roads.walks];
            surfaces.into_iter().flat_map(|one| &one.positions)
        };
        let low = covered().map(ground).fold(Vec2::MAX, Vec2::min);
        let high = covered().map(ground).fold(Vec2::MIN, Vec2::max);
        let city = city::build(&roads, low, high);
        Ok(Self {
            plan,
            roads,
            signals,
            city,
            low,
            high,
        })
    }

    /// 离路网中央最近、有信号灯的十字路口。
    pub fn main_junction(&self) -> Option<&plan::Junction> {
        let middle = (self.low + self.high) * 0.5;
        let away = |one: &plan::Junction| Vec2::new(one.centre.x, one.centre.z).distance(middle);
        let is_signalled = |arm: &plan::Arm| arm.entries().any(plan::Mouth::is_signalled);
        self.plan
            .junctions
            .iter()
            .filter(|one| one.arms.len() == 4 && one.arms.iter().any(is_signalled))
            .min_by(|a, b| away(a).total_cmp(&away(b)))
    }
}
