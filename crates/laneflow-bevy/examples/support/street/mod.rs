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

use bevy_math::Vec2;
use laneflow_static_network::SharedNetworkRevision;

/// 远看时车画大一些，才看得见：最多大出这个比例。
const GROWTH: f32 = 0.35;

/// 路网里没有、由示例决定的陪衬。
pub(super) struct Setting<'a> {
    /// 地面比路网四周多铺多宽（米）；路的外侧才有地方盖楼。
    pub margin: f32,
    /// 楼的高度上限（米）。
    pub tallest: f32,
    /// 示例指定位置的楼。
    pub landmarks: &'a [city::Landmark],
    /// 之后会换上的路网：地面铺到能容下它，楼也给它让出地方。
    pub later: Option<&'a SharedNetworkRevision>,
}

impl Default for Setting<'_> {
    fn default() -> Self {
        Self {
            margin: 0.0,
            tallest: f32::MAX,
            landmarks: &[],
            later: None,
        }
    }
}

/// 一张路网的全部街景。
#[derive(Clone)]
pub(super) struct Street {
    pub plan: plan::Plan,
    pub roads: roads::Roads,
    pub signals: signals::Signals,
    pub city: city::City,
    /// 地面在水平面上的范围。
    pub low: Vec2,
    pub high: Vec2,
    lane_width: f32,
}

impl Street {
    /// 远看时车最多画大多少。有的拐角只够原尺寸的车驶过，那样的路网里不画大。
    pub fn car_growth(&self) -> f32 {
        if self.roads.is_tight { 0.0 } else { GROWTH }
    }

    pub fn read(revision: &SharedNetworkRevision, lane_width: f32) -> Result<Self, String> {
        Self::read_with(revision, lane_width, &Setting::default())
    }

    pub fn read_with(
        revision: &SharedNetworkRevision,
        lane_width: f32,
        setting: &Setting,
    ) -> Result<Self, String> {
        let lay = |revision| -> Result<_, String> {
            let plan = plan::Plan::read(revision, lane_width)?;
            let roads = roads::build(&plan, lane_width, setting.landmarks);
            Ok((plan, roads))
        };
        let (plan, roads) = lay(revision)?;
        let later = setting.later.map(lay).transpose()?.map(|(_, roads)| roads);
        let all: Vec<&roads::Roads> = std::iter::once(&roads).chain(&later).collect();
        let covered = || {
            let surfaces = all.iter().flat_map(|roads| [&roads.asphalt, &roads.walks]);
            let points = surfaces.flat_map(|one| &one.positions);
            points.map(|point| Vec2::new(point.x, point.z))
        };
        let low = covered().fold(Vec2::MAX, Vec2::min) - setting.margin;
        let high = covered().fold(Vec2::MIN, Vec2::max) + setting.margin;
        let city = city::build(&all, low, high, setting);
        Ok(Self {
            signals: signals::build(&plan, &roads, lane_width),
            plan,
            roads,
            city,
            low,
            high,
            lane_width,
        })
    }

    /// 换上另一张路网：路和信号灯重画，楼和空地上的树不动。
    pub fn repave(
        &mut self,
        revision: &SharedNetworkRevision,
        landmarks: &[city::Landmark],
    ) -> Result<(), String> {
        self.plan = plan::Plan::read(revision, self.lane_width)?;
        self.roads = roads::build(&self.plan, self.lane_width, landmarks);
        self.signals = signals::build(&self.plan, &self.roads, self.lane_width);
        self.city.street_trees = city::street_trees(&self.roads);
        Ok(())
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
