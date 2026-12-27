//! 只在绑定时按路线出现次序检查车体。沿用运动内核的车尾位置和冲突清空边界。

use laneflow_static_contract::{
    DesignVehicle, DimensionError, LaneEdgeId, LaneEdgeOrdinal, ManeuverPathId, VehicleDimensions,
};
use laneflow_static_network::{SharedNetworkRevision, VehicleProfileView};
use thiserror::Error;

use super::state::WorldState;
use super::tables::{CompiledRoute, ManeuverOccurrence, RouteRearPosition, route_rear_position};
use crate::{RouteHandle, VehicleState, VehicleStatus};

/// 首个不满足设计车辆的路线出现。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VehicleDesignTarget {
    /// 道路车道边或横移扫过的边。
    Edge {
        /// 在绑定路线上的出现下标。横移侧边使用对应侧的交接下标。
        index: u32,
        /// 边的稳定标识。
        edge: LaneEdgeId,
    },
    /// 一次完整机动，两个下标均相对本条路线。
    Path {
        /// 机动路径稳定标识。
        path: ManeuverPathId,
        /// 进口出现。
        entry: u32,
        /// 出口出现。
        exit: u32,
    },
}

/// 静态尺寸拒绝。相同输入的重试及降低初速不会改变结果。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum VehicleDesignError {
    /// 车身超出道路或路径的许可范围。
    #[error("路线出现 {target:?} 超出尺寸范围，{violation:?}")]
    Outside {
        /// 首个失败的边或机动。
        target: VehicleDesignTarget,
        /// 首个失败的项目、方向、实值和界限，单位毫米。
        violation: DimensionError,
    },
    /// 原路线与候选路线上的未清空机动无法逐一对应。
    #[error("未清空机动的出现位置改变，{0:?}")]
    ChangedOccurrence(VehicleDesignTarget),
    /// 游标、身份或车体不能从已绑定的路网和路线还原。
    #[error("无法从路线确定车体或机动出现位置")]
    Unresolved,
}

use VehicleDesignError::Unresolved;

#[derive(Clone, Copy)]
pub(crate) struct BodyBinding<'a> {
    revision: &'a SharedNetworkRevision,
    body: VehicleDimensions,
}

impl<'a> BodyBinding<'a> {
    pub(crate) fn new(
        revision: &'a SharedNetworkRevision,
        profile: VehicleProfileView,
    ) -> Result<Self, VehicleDesignError> {
        let g = profile.geometry();
        let body = VehicleDimensions::new(g.width_mm, profile.length_mm(), g.rear_overhang_mm)
            .map_err(|_| Unresolved)?;
        Ok(Self { revision, body })
    }

    fn check(
        self,
        design: DesignVehicle,
        target: impl FnOnce() -> Option<VehicleDesignTarget>,
    ) -> Result<(), VehicleDesignError> {
        if let Err(violation) = design.admit(self.revision.traffic().vehicle_minimums(), self.body)
        {
            return Err(VehicleDesignError::Outside {
                target: target().ok_or(Unresolved)?,
                violation,
            });
        }
        Ok(())
    }

    /// 横移窗口中可能包含没有路线出现下标的额外边。
    pub(crate) fn allows_edge(self, edge: LaneEdgeOrdinal) -> bool {
        let traffic = self.revision.traffic();
        traffic
            .lane_design(edge)
            .is_some_and(|design| design.admit(traffic.vehicle_minimums(), self.body).is_ok())
    }

    pub(crate) fn edge(self, index: u32, edge: LaneEdgeOrdinal) -> Result<(), VehicleDesignError> {
        self.check(
            self.revision
                .traffic()
                .lane_design(edge)
                .ok_or(Unresolved)?,
            || {
                Some(VehicleDesignTarget::Edge {
                    index,
                    edge: self.revision.identity().stable_id(edge)?,
                })
            },
        )
    }

    /// 调用方先核对类别。机动按进口边出现顺序排列，进口边先于机动，机动先于下一条边。
    pub(crate) fn check_route(
        self,
        edges: &[LaneEdgeOrdinal],
        maneuvers: &[ManeuverOccurrence],
        scope: Scope<'_>,
    ) -> Result<(), VehicleDesignError> {
        let mut next = maneuvers.iter().enumerate().peekable();
        for (i, &edge) in edges.iter().enumerate() {
            let index = u32::try_from(i).map_err(|_| Unresolved)?;
            if index >= scope.first_edge() {
                self.edge(index, edge)?;
            }
            while let Some(&(n, m)) = next.peek() {
                if m.entry_route_edge_index != index {
                    break;
                }
                next.next();
                if m.exit_route_edge_index <= scope.entered && !scope.retained(n, m) {
                    continue;
                }
                self.check(
                    self.revision
                        .traffic()
                        .path_design(m.path)
                        .ok_or(Unresolved)?,
                    || target(self.revision, m),
                )?;
            }
        }
        if next.next().is_some() {
            return Err(Unresolved);
        }
        Ok(())
    }
}

pub(super) fn target(
    revision: &SharedNetworkRevision,
    m: &ManeuverOccurrence,
) -> Option<VehicleDesignTarget> {
    Some(VehicleDesignTarget::Path {
        path: revision.identity().stable_id(m.path)?,
        entry: m.entry_route_edge_index,
        exit: m.exit_route_edge_index,
    })
}

/// 停放和完成状态仅核对保留的后缀，不虚构车身道路占用。
#[derive(Clone, Copy)]
pub(crate) struct Scope<'a> {
    /// 几何游标用于比较两次出现的相对位置。
    cursor: u32,
    /// 已进入的最后一条边，决定哪些机动仍在前方。
    entered: u32,
    rear: Option<RouteRearPosition>,
    held: Option<u32>,
    conflicts: &'a [super::tables::ConflictPassageOccurrence],
}

impl<'a> Scope<'a> {
    pub(crate) fn suffix(cursor: u32) -> Self {
        Self {
            cursor,
            entered: cursor,
            rear: None,
            held: None,
            conflicts: &[],
        }
    }

    fn first_edge(self) -> u32 {
        match self.rear {
            Some(RouteRearPosition::BeforeRouteStart) => 0,
            Some(RouteRearPosition::Position(p)) => p.route_edge_index,
            None => self.cursor,
        }
    }

    fn retained(self, n: usize, m: &ManeuverOccurrence) -> bool {
        if self.held == Some(n as u32) {
            return true;
        }
        let Some(rear) = self.rear else { return false };
        if m.entry_route_edge_index >= self.entered {
            return false;
        }
        if self.first_edge() < m.exit_route_edge_index {
            return true;
        }
        let start = self
            .conflicts
            .partition_point(|c| c.maneuver_index < n as u32);
        self.conflicts[start..]
            .iter()
            .take_while(|c| c.maneuver_index == n as u32)
            .any(|c| match rear {
                RouteRearPosition::BeforeRouteStart => true,
                RouteRearPosition::Position(p) => p < c.clearance,
            })
    }

    fn active(
        route: &'a CompiledRoute,
        lengths: &[u32],
        cursor: u32,
        progress: u32,
        carry: u16,
        length: u32,
        held: Option<u32>,
    ) -> Result<Self, VehicleDesignError> {
        let rear = route_rear_position(
            lengths,
            &route.edges,
            cursor as usize,
            progress,
            carry,
            length,
        )
        .ok_or(Unresolved)?;
        let edge = route.edges.get(cursor as usize).ok_or(Unresolved)?;
        let at_end = progress == lengths[edge.index()] && cursor as usize + 1 < route.edges.len();
        let geometric = cursor + u32::from(at_end);
        // 无门接缝的两种坐标等价。停在门线时仍核对前方路径，预约由 retained 独立保护。
        let entered = if route.at_gate_line(cursor as usize, progress, lengths) {
            cursor
        } else {
            geometric
        };
        if held.is_some_and(|index| index as usize >= route.maneuvers.len()) {
            return Err(Unresolved);
        }
        Ok(Self {
            cursor: geometric,
            entered,
            rear: Some(rear),
            held,
            conflicts: &route.conflicts,
        })
    }
}

impl WorldState {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn check_route_design(
        &self,
        route: RouteHandle,
        profile: VehicleProfileView,
        cursor: u32,
        progress: u32,
        carry: u16,
        status: VehicleStatus,
        held: Option<u32>,
    ) -> Result<(), VehicleDesignError> {
        let route = self.compiled_route(route).ok_or(Unresolved)?;
        let revision = &self.binding.revision;
        let scope = if status == VehicleStatus::Active {
            Scope::active(
                route,
                revision.traffic().lane_lengths_millimetres(),
                cursor,
                progress,
                carry,
                profile.length_mm(),
                held,
            )?
        } else {
            Scope::suffix(cursor)
        };
        BodyBinding::new(revision, profile)?.check_route(&route.edges, &route.maneuvers, scope)
    }

    pub(crate) fn check_state_design(
        &self,
        state: VehicleState,
        held: Option<u32>,
    ) -> Result<(), VehicleDesignError> {
        let profile = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(state.profile)
            .ok_or(Unresolved)?;
        self.check_route_design(
            state.route,
            profile,
            state.route_edge_index,
            state.progress_mm,
            state.carry_um,
            state.status,
            held,
        )
    }

    fn active_path_scope(
        &self,
        state: VehicleState,
        held: Option<u32>,
    ) -> Result<(&CompiledRoute, Scope<'_>), VehicleDesignError> {
        let route = self.compiled_route(state.route).ok_or(Unresolved)?;
        let scope = Scope::active(
            route,
            self.binding.revision.traffic().lane_lengths_millimetres(),
            state.route_edge_index,
            state.progress_mm,
            state.carry_um,
            state.length_mm,
            held,
        )?;
        Ok((route, scope))
    }

    /// 只比较仍占用或尚有预约的机动。裁去无关前缀不会改变两个相对位置。
    pub(crate) fn preserve_active_paths(
        &self,
        old: VehicleState,
        candidate: &Self,
        new: VehicleState,
        new_held: Option<u32>,
    ) -> Result<(), VehicleDesignError> {
        if old.status != VehicleStatus::Active {
            return Ok(());
        }
        let old_held = self
            .conflict_reservation(old.handle)
            .map(|r| r.maneuver_occurrence_index());
        let (a, sa) = self.active_path_scope(old, old_held)?;
        let (b, sb) = candidate.active_path_scope(new, new_held)?;
        let mut left = a
            .maneuvers
            .iter()
            .enumerate()
            .filter(|(i, m)| sa.retained(*i, m));
        let mut right = b
            .maneuvers
            .iter()
            .enumerate()
            .filter(|(i, m)| sb.retained(*i, m));
        loop {
            let x = left.next().map(|(_, m)| m);
            let y = right.next().map(|(_, m)| m);
            let Some(x) = x else {
                return match y {
                    Some(y) => Err(VehicleDesignError::ChangedOccurrence(
                        target(&candidate.binding.revision, y).ok_or(Unresolved)?,
                    )),
                    None => Ok(()),
                };
            };
            let prior = target(&self.binding.revision, x).ok_or(Unresolved)?;
            let same = y.is_some_and(|y| {
                let relative = |m: &ManeuverOccurrence, cursor: u32| {
                    (
                        i64::from(m.entry_route_edge_index) - i64::from(cursor),
                        i64::from(m.exit_route_edge_index) - i64::from(cursor),
                    )
                };
                self.binding.revision.identity().stable_id(x.path)
                    == candidate.binding.revision.identity().stable_id(y.path)
                    && relative(x, sa.cursor) == relative(y, sb.cursor)
            });
            if !same {
                return Err(VehicleDesignError::ChangedOccurrence(prior));
            }
        }
    }
}
