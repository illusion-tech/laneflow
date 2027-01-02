//! 绑定时按路线出现次序检查车体，步进时核对借道跟车与限速。共用车尾位置和冲突清空边界。

use laneflow_static_contract::{
    DesignVehicle, DimensionError, LaneEdgeId, LaneEdgeOrdinal, ManeuverPathId, VehicleDimensions,
};
use laneflow_static_network::{SharedNetworkRevision, VehicleProfileView};
use thiserror::Error;

use super::state::{WorldBindingState, WorldState};
use super::tables::{CompiledRoute, ManeuverOccurrence, RouteRearPosition, route_rear_position};
use crate::{RouteHandle, VehicleState, VehicleStatus};

mod approach;
mod entry;
mod following;
mod motion;
mod preference;
mod steering;
#[cfg(test)]
pub(crate) use following::take_gap_work;
pub(in crate::kernel) use motion::HandoffLeader;
pub use preference::RouteDisplayPreference;
pub use steering::BorrowedSteeringViolation;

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

/// 车型、机动出现及在途车辆静态绑定的首次拒绝。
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
    /// 用验证限速而非车辆初速核对，任一车轮未证即拒绝。
    #[error("借道机动 {target:?} 不满足转向要求，{violation}")]
    Steering {
        /// 借道机动的路线出现。
        target: VehicleDesignTarget,
        /// 车轮、判据和保守界。
        violation: BorrowedSteeringViolation,
    },
    /// 放入或恢复时，借道范围内的车速超过允许值。
    #[error("借道机动 {target:?} 车速 {speed_mm_s} mm/s 超过 {limit_mm_s} mm/s")]
    BorrowedSpeed {
        /// 借道机动的路线出现。
        target: VehicleDesignTarget,
        /// 当前车速。
        speed_mm_s: u32,
        /// 覆盖该段的限速。
        limit_mm_s: u32,
    },
    /// 绑定后，车尾清空借道机动前的限速下降连紧急制动也来不及满足。
    #[error(
        "借道机动 {target:?} 前方第 {index} 条边限速 {limit_mm_s} mm/s，车速 {speed_mm_s} mm/s，剩余 {room_mm} mm 不足以降速"
    )]
    BorrowedBraking {
        /// 仍需保护的借道机动。
        target: VehicleDesignTarget,
        /// 首个来不及降速的目标边在路线上的出现下标。
        index: u32,
        /// 当前车速。
        speed_mm_s: u32,
        /// 目标边限速。
        limit_mm_s: u32,
        /// 至限速下降处的整毫米距离。
        room_mm: u32,
    },
    /// 给定路线缺少仍可能占用的借道机动或相关冲突通行段的来路。
    #[error("路线从 {0:?} 开始，无法确认已清空上游机动及通行段")]
    MissingApproach(VehicleDesignTarget),
    /// 后车没有保留 1 mm 净距，或不能在既有跟车停车界内停住。
    #[error(
        "机动 {target:?} 跟车不可行，前车 {leader:?}，后车 {follower:?}，间隙 {gap_mm} mm，后车余数 {carry_um} µm"
    )]
    BorrowedGap {
        /// 要求保留净距的机动出现。普通后车在共用进口取前车的借道出现，在共用出口取自身出现。
        target: VehicleDesignTarget,
        /// 前车，放入试算时可能为尚未入槽的新车。
        leader: crate::VehicleHandle,
        /// 后车，放入试算时可能为尚未入槽的新车。
        follower: crate::VehicleHandle,
        /// 拍初车尾间隙，尚未归零。
        gap_mm: i64,
        /// 后车位置余数。
        carry_um: u16,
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

    /// 配时覆盖只排除通过整次机动时一定会被静态绑定拒绝的车型。
    pub(crate) fn allows_path(
        self,
        path: laneflow_static_contract::ManeuverPathOrdinal,
        profile: VehicleProfileView,
        proof: Option<laneflow_static_contract::BorrowedSteering>,
    ) -> Result<bool, VehicleDesignError> {
        let traffic = self.revision.traffic();
        let view = traffic.maneuvers().maneuver_path(path).ok_or(Unresolved)?;
        let design = traffic.path_design(path).ok_or(Unresolved)?;
        Ok(design.admit(traffic.vehicle_minimums(), self.body).is_ok()
            && view.edges().iter().all(|&edge| self.allows_edge(edge))
            && proof.is_none_or(|p| {
                steering::check(profile.geometry(), profile.length_mm(), p).is_ok()
            }))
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
        binding: &WorldBindingState,
        profile: VehicleProfileView,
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
                if let Some(proof) = binding.borrowed_steering(m.path) {
                    let target = target(self.revision, m).ok_or(Unresolved)?;
                    steering::check(profile.geometry(), profile.length_mm(), proof)
                        .map_err(|violation| VehicleDesignError::Steering { target, violation })?;
                    if scope.checks_speed_for(m) {
                        let limits = self
                            .revision
                            .traffic()
                            .lane_speed_limits_millimetres_per_second();
                        let edge = edges.get(scope.entered as usize).ok_or(Unresolved)?;
                        // 受信编制已按后轴行程换算核对受影响边的发布限速。
                        // V 约束后轴，不能直接当作整条进口边的前杠限速。
                        let limit_mm_s = limits[edge.index()];
                        if scope.speed_mm_s > limit_mm_s {
                            return Err(VehicleDesignError::BorrowedSpeed {
                                target,
                                speed_mm_s: scope.speed_mm_s,
                                limit_mm_s,
                            });
                        }
                    }
                }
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
    speed_mm_s: u32,
    held: Option<u32>,
    conflicts: &'a [super::tables::ConflictPassageOccurrence],
}

impl<'a> Scope<'a> {
    pub(crate) fn suffix(cursor: u32) -> Self {
        Self {
            cursor,
            entered: cursor,
            rear: None,
            speed_mm_s: 0,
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

    fn checks_speed_for(self, m: &ManeuverOccurrence) -> bool {
        // 转向区间可以延伸到进口之前的前驱。车尾到达出口时已回正，
        // 尚未释放的预约只延续资格和跟入约束。
        self.rear.is_some() && self.first_edge() < m.exit_route_edge_index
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

    fn in_borrowed_range(self, n: usize, m: &ManeuverOccurrence) -> bool {
        self.rear.is_some()
            && (self.retained(n, m)
                || (m.entry_route_edge_index <= self.entered
                    && self.entered < m.exit_route_edge_index))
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
            speed_mm_s: 0,
            held,
            conflicts: &route.conflicts,
        })
    }
}

impl WorldBindingState {
    /// 通用限速预检先于类别与车型绑定。降速时由后续车型绑定按实际进入边报告借道路径；
    /// 升速时也不能按接缝的上游坐标提前拒绝。没有借道约束的路线沿用原判据。
    pub(crate) fn exceeds_binding_speed(
        &self,
        route: &CompiledRoute,
        cursor: u32,
        progress: u32,
        speed: u32,
        length: u32,
        status: VehicleStatus,
    ) -> bool {
        let traffic = self.revision.traffic();
        let limits = traffic.lane_speed_limits_millimetres_per_second();
        let edge = route.edges[cursor as usize];
        if speed <= limits[edge.index()] {
            return false;
        }
        let lengths = traffic.lane_lengths_millimetres();
        if status != VehicleStatus::Active
            || !self.has_borrowed_turns()
            || progress != lengths[edge.index()]
        {
            return true;
        }
        // 边末端只允许零余数。与车型绑定共用门线判定和车尾范围。
        let Ok(scope) = Scope::active(route, lengths, cursor, progress, 0, length, None) else {
            return true;
        };
        speed > limits[route.edges[scope.entered as usize].index()]
            || !route
                .maneuvers
                .iter()
                .any(|m| scope.checks_speed_for(m) && self.borrowed_steering(m.path).is_some())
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
        speed_mm_s: u32,
        status: VehicleStatus,
        held: Option<u32>,
    ) -> Result<(), VehicleDesignError> {
        let route = self.compiled_route(route).ok_or(Unresolved)?;
        let revision = &self.binding.revision;
        let mut scope = if status == VehicleStatus::Active {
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
        if self.binding.has_borrowed_turns() && scope.rear.is_some() && scope.first_edge() == 0 {
            let rear_mm = route.mileage_mm(cursor, progress).ok_or(Unresolved)?
                - i64::from(profile.length_mm());
            approach::check(
                &self.binding,
                *route.edges.first().ok_or(Unresolved)?,
                rear_mm,
            )?;
        }
        scope.speed_mm_s = speed_mm_s;
        BodyBinding::new(revision, profile)?.check_route(
            &self.binding,
            profile,
            &route.edges,
            &route.maneuvers,
            scope,
        )?;
        if self.binding.has_borrowed_turns() && scope.rear.is_some() && speed_mm_s > 0 {
            self.check_borrowed_braking(route, profile, scope, cursor, progress)?;
        }
        Ok(())
    }

    fn check_borrowed_braking(
        &self,
        route: &CompiledRoute,
        profile: VehicleProfileView,
        scope: Scope<'_>,
        cursor: u32,
        progress: u32,
    ) -> Result<(), VehicleDesignError> {
        let mut borrowed = route
            .maneuvers
            .iter()
            .filter(|m| {
                scope.checks_speed_for(m) && self.binding.borrowed_steering(m.path).is_some()
            })
            .peekable();
        if borrowed.peek().is_none() {
            return Ok(());
        }
        // 与运动内核按同一紧急档取整到微米。差带内可清除余数，不从整毫米房间再扣 carry。
        let speed = scope.speed_mm_s;
        let Some((drop, room_mm)) =
            self.unreachable_drop(route, cursor as usize, progress, speed, |limit, room| {
                laneflow_motion_kernel::braking_distance_to_speed_um(
                    speed,
                    limit,
                    profile.emergency_decel(),
                ) <= u64::from(room) * 1_000
            })
        else {
            return Ok(());
        };
        // 证明只延续到车尾清空出口。其后不再干预普通路段在线降速的既有规则。
        let index = drop
            .from_route_edge_index
            .checked_add(1)
            .ok_or(Unresolved)?;
        let boundary = route.mileage_mm(index, 0).ok_or(Unresolved)?;
        for m in borrowed {
            let exit = route
                .mileage_mm(m.exit_route_edge_index, 0)
                .ok_or(Unresolved)?;
            if boundary <= exit + i64::from(profile.length_mm()) {
                return Err(VehicleDesignError::BorrowedBraking {
                    target: target(&self.binding.revision, m).ok_or(Unresolved)?,
                    index,
                    speed_mm_s: speed,
                    limit_mm_s: drop.target_mm_s,
                    room_mm,
                });
            }
        }
        Ok(())
    }

    pub(crate) fn check_state_design(
        &self,
        state: VehicleState,
        held: Option<u32>,
    ) -> Result<(), VehicleDesignError> {
        let profile = self.binding.profiles.get(state.profile).ok_or(Unresolved)?;
        self.check_route_design(
            state.route,
            profile,
            state.route_edge_index,
            state.progress_mm,
            state.carry_um,
            state.speed_mm_s,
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
