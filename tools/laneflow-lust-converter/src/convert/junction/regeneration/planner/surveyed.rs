//! 整网核查留下的规划结果，供逐来源组转换取用。
//!
//! 路口外的车道只用来判断候选连接是否新靠近它们。转换裁剪路网后，看得到的车道比核查时少；
//! 只要曾使候选落选的车道都还在，每一次判断就都与核查时相同，规划结果也相同。

use std::collections::{BTreeMap, BTreeSet};

use laneflow_compiler::GeometryDirectionProfile;

use super::{JunctionPlan, MissingConnection, PlannedShape, Planner, Point, Side};
use crate::output::{
    emit::junction_regeneration::JunctionReplacement, geom::junction_curve::RadiusGoal,
};

/// 一个路口的规划结果，连同它所依据的输入。
pub(crate) struct SurveyedPlan {
    inputs: PlanInputs,
    /// 曾使候选落选的路口外车道，每次落选记一条。
    blocking: BTreeSet<String>,
    replacements: Vec<JunctionReplacement>,
    shapes: Vec<PlannedShape>,
    /// 没有取得连接的机动在 [`PlanInputs::maneuvers`] 里的序号和原因。
    missing: Vec<(usize, MissingConnection)>,
    /// 同一路口都按转弯的目标规划的结果。核查时为比较而规划过才有。
    turn_targets: Option<Box<Self>>,
}

/// 规划读取的全部输入。由其中几项算出的数据不另列。
struct PlanInputs {
    direction: GeometryDirectionProfile,
    maneuvers: Vec<ManeuverInputs>,
    ends: BTreeMap<(String, Side), std::result::Result<EndInputs, String>>,
    nearby: BTreeMap<String, LaneInputs>,
}

#[derive(PartialEq)]
struct ManeuverInputs {
    path_id: String,
    lanes: [String; 2],
    related: BTreeSet<String>,
    internal: Vec<Point>,
    rings: [Vec<[f64; 2]>; 3],
    target: RadiusGoal,
    goal: RadiusGoal,
    wanted: [f64; 2],
    taper_m: f64,
    turns: bool,
}

#[derive(PartialEq)]
struct EndInputs {
    points: Vec<Point>,
    arrival_m: Option<f64>,
    reach_m: f64,
}

#[derive(PartialEq)]
struct LaneInputs {
    points: Vec<Point>,
    published: Option<Vec<Point>>,
}

impl PlanInputs {
    fn of(planner: &Planner<'_, '_>) -> Self {
        Self {
            direction: planner.source.direction,
            maneuvers: (planner.maneuvers.iter())
                .map(|maneuver| ManeuverInputs {
                    path_id: maneuver.path_id.to_owned(),
                    lanes: maneuver.keys().map(|(lane, _)| lane.to_owned()),
                    related: (planner.related[maneuver.path_id].iter())
                        .map(|&lane| lane.to_owned())
                        .collect(),
                    internal: maneuver.internal.clone(),
                    rings: maneuver.rings.clone(),
                    target: maneuver.target.clone(),
                    goal: maneuver.goal.clone(),
                    wanted: maneuver.wanted,
                    taper_m: maneuver.taper_m,
                    turns: maneuver.turns,
                })
                .collect(),
            ends: (planner.ends.iter())
                .map(|(&(lane, side), end)| {
                    let end = end.as_ref().map_err(Clone::clone).map(|end| EndInputs {
                        points: end.points.clone(),
                        arrival_m: end.arrival_m(),
                        reach_m: end.reach_m(),
                    });
                    ((lane.to_owned(), side), end)
                })
                .collect(),
            nearby: (planner.nearby.iter())
                .map(|lane| {
                    let inputs = LaneInputs {
                        points: lane.points.clone(),
                        published: lane.published.clone(),
                    };
                    (lane.id.clone(), inputs)
                })
                .collect(),
        }
    }
}

impl SurveyedPlan {
    /// 规划一个路口，并留下可供取用的结果。
    pub(in crate::convert::junction::regeneration) fn record<'p>(
        planner: &Planner<'_, 'p>,
    ) -> (Self, JunctionPlan<'p>) {
        planner.blocking.borrow_mut().clear();
        let (plan, fallback) = planner.plan_with_fallback();
        let mut surveyed = Self::of(planner, &plan);
        surveyed.turn_targets = fallback.map(|(planner, plan)| Box::new(Self::of(&planner, &plan)));
        (surveyed, plan)
    }

    fn of(planner: &Planner<'_, '_>, plan: &JunctionPlan<'_>) -> Self {
        let index = |path_id: &str| {
            (planner.maneuvers.iter())
                .position(|maneuver| maneuver.path_id == path_id)
                .expect("planned maneuver")
        };
        Self {
            inputs: PlanInputs::of(planner),
            blocking: (planner.blocking.borrow().iter())
                .map(|&lane| lane.to_owned())
                .collect(),
            replacements: plan.replacements.clone(),
            shapes: plan.shapes.clone(),
            missing: (plan.missing.iter())
                .map(|(path_id, reason)| (index(path_id), reason.clone()))
                .collect(),
            turn_targets: None,
        }
    }

    /// `planner` 规划的结果必然与留下的相同时，返回留下的结果。
    pub(in crate::convert::junction::regeneration) fn plan_for<'p>(
        &self,
        planner: &Planner<'_, 'p>,
    ) -> Option<JunctionPlan<'p>> {
        let inputs = PlanInputs::of(planner);
        std::iter::once(self)
            .chain(self.turn_targets.as_deref())
            .find_map(|surveyed| surveyed.reuse(&inputs, planner))
    }

    fn reuse<'p>(
        &self,
        inputs: &PlanInputs,
        planner: &Planner<'_, 'p>,
    ) -> Option<JunctionPlan<'p>> {
        let same = inputs.direction == self.inputs.direction
            && inputs.maneuvers == self.inputs.maneuvers
            && inputs.ends == self.inputs.ends
            && (inputs.nearby.iter()).all(|(id, lane)| self.inputs.nearby.get(id) == Some(lane))
            && (self.blocking.iter()).all(|id| inputs.nearby.contains_key(id));
        same.then(|| JunctionPlan {
            replacements: self.replacements.clone(),
            shapes: self.shapes.clone(),
            missing: (self.missing.iter())
                .map(|(index, reason)| (planner.maneuvers[*index].path_id, reason.clone()))
                .collect(),
        })
    }
}
