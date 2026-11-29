use laneflow_static_contract::WaitingZoneOrdinal;

use crate::{RouteHandle, VehicleHandle};

/// 车辆在一个 stateful maneuver occurrence 中的已提交阶段。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ManeuverTraversalPhase {
    /// 已进入 occurrence，但尚未跨过下一道 Gate。
    PreGate {
        /// 下一道待跨 Gate 的 hop 下标。
        next_gate_hop: u32,
    },
    /// 已跨过至少一道 Gate，当前未因 release Gate 等待。
    Committed {
        /// 最近跨过的 Gate 的 hop 下标。
        last_crossed_gate_hop: u32,
    },
    /// 已到达所持 membership 的 release Gate，且该 Gate 是最终硬约束归因。
    Waiting {
        /// 作为最终硬约束的 release Gate hop 下标。
        release_gate_hop: u32,
    },
    /// 已 crossing，继续持有 Conflict/downstream authority，直到车尾清空全部 coverage。
    /// reservation 内容只由 `ConflictArbiter` 按 vehicle owner 保存；这里仅保留
    /// 与 Waiting traversal 共用的 admission Gate 路线锚点。
    Clearing {
        /// 与 Waiting traversal 共用的准入 Gate hop 下标。
        admission_gate_hop: u32,
    },
}

/// 车辆当前 stateful maneuver occurrence 的语义状态。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ManeuverTraversalState {
    pub(crate) route: RouteHandle,
    pub(crate) maneuver_occurrence_index: u32,
    pub(crate) phase: ManeuverTraversalPhase,
}

impl ManeuverTraversalState {
    /// 返回遍历所属的路线句柄。
    #[must_use]
    pub const fn route(self) -> RouteHandle {
        self.route
    }

    /// 返回机动出现记录下标。
    #[must_use]
    pub const fn maneuver_occurrence_index(self) -> u32 {
        self.maneuver_occurrence_index
    }

    /// 返回当前遍历阶段。
    #[must_use]
    pub const fn phase(self) -> ManeuverTraversalPhase {
        self.phase
    }
}

/// 车辆持有的 WaitingZone 语义 membership。队列 link 不属于该持久语义。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WaitingMembership {
    pub(crate) waiting_zone: WaitingZoneOrdinal,
    pub(crate) admission_sequence: u64,
    pub(crate) release_hop: u32,
}

impl WaitingMembership {
    /// 返回 membership 所属的等待区序号。
    #[must_use]
    pub const fn waiting_zone(self) -> WaitingZoneOrdinal {
        self.waiting_zone
    }

    /// 返回准入时分配的准入序号。
    #[must_use]
    pub const fn admission_sequence(self) -> u64 {
        self.admission_sequence
    }

    /// 返回释放 membership 的 release hop 下标。
    #[must_use]
    pub const fn release_hop(self) -> u32 {
        self.release_hop
    }
}

/// WaitingZone 的只读已提交计数。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WaitingZoneSnapshot {
    pub(crate) zone: WaitingZoneOrdinal,
    pub(crate) occupancy: u32,
    pub(crate) max_occupancy: u32,
    pub(crate) next_admission_sequence: u64,
}

impl WaitingZoneSnapshot {
    /// 返回等待区序号。
    #[must_use]
    pub const fn zone(self) -> WaitingZoneOrdinal {
        self.zone
    }

    /// 返回当前占用数（辆）。
    #[must_use]
    pub const fn occupancy(self) -> u32 {
        self.occupancy
    }

    /// 返回容量上限（辆）。
    #[must_use]
    pub const fn max_occupancy(self) -> u32 {
        self.max_occupancy
    }

    /// 返回下一次准入将分配的准入序号。
    #[must_use]
    pub const fn next_admission_sequence(self) -> u64 {
        self.next_admission_sequence
    }
}

/// 按 zone、admission sequence 排列的只读 member 行。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WaitingZoneMember {
    pub(crate) zone: WaitingZoneOrdinal,
    pub(crate) vehicle: VehicleHandle,
    pub(crate) admission_sequence: u64,
    pub(crate) release_hop: u32,
}

impl WaitingZoneMember {
    /// 返回成员所属的等待区序号。
    #[must_use]
    pub const fn zone(self) -> WaitingZoneOrdinal {
        self.zone
    }

    /// 返回成员车辆句柄。
    #[must_use]
    pub const fn vehicle(self) -> VehicleHandle {
        self.vehicle
    }

    /// 返回准入时分配的准入序号。
    #[must_use]
    pub const fn admission_sequence(self) -> u64 {
        self.admission_sequence
    }

    /// 返回释放 membership 的 release hop 下标。
    #[must_use]
    pub const fn release_hop(self) -> u32 {
        self.release_hop
    }
}

/// Waiting admission 没有取得 claim 的原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitingNoGrantReason {
    /// 等待区占用达到 `max_occupancy`。
    Capacity,
    /// 已占用存储、最小间隙与车长之和超过该入口的本地存储长度。
    PhysicalStorage,
    /// 本地可准入，但组合资源未取得。
    CombinedResource(crate::ConflictNoGrantReason),
}

/// 刚完成 successful tick 的 Waiting admission 决定。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitingDecisionOutcome {
    /// 本地预选可行，但该 entry 未进入本 tick 的组合资源求值。
    Deferred,
    /// 车辆停在限制性 Gate 边界，本拍未做准入求值。
    NotEvaluated,
    /// Gate 非限制（如释放门）或未触发接触/越界，无需准入求值；车辆不必停在
    /// 边界。
    NotRequired,
    /// 仲裁授予入场；为阶段性授予——运动投影回落到门内时不分配准入序号、
    /// 不提交成员关系。
    Granted,
    /// 未取得准入，附拒绝原因。
    NoGrant(WaitingNoGrantReason),
}

/// Waiting decision 的稳定 route anchor。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WaitingRouteAnchor {
    pub(crate) route: RouteHandle,
    pub(crate) maneuver_occurrence_index: u32,
    pub(crate) hop: u32,
}

impl WaitingRouteAnchor {
    /// 返回锚点所属的路线句柄。
    #[must_use]
    pub const fn route(self) -> RouteHandle {
        self.route
    }

    /// 返回机动出现记录下标。
    #[must_use]
    pub const fn maneuver_occurrence_index(self) -> u32 {
        self.maneuver_occurrence_index
    }

    /// 返回锚点所在的路线 hop 下标。
    #[must_use]
    pub const fn hop(self) -> u32 {
        self.hop
    }
}

/// 一条 Waiting admission 决定。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WaitingDecision {
    pub(crate) vehicle: VehicleHandle,
    pub(crate) vehicle_update_sequence: u32,
    pub(crate) zone: Option<WaitingZoneOrdinal>,
    pub(crate) anchor: WaitingRouteAnchor,
    pub(crate) outcome: WaitingDecisionOutcome,
}

impl WaitingDecision {
    /// 返回决定针对的车辆句柄。
    #[must_use]
    pub const fn vehicle(self) -> VehicleHandle {
        self.vehicle
    }

    /// 返回车辆在稳定更新顺序中的下标。
    #[must_use]
    pub const fn vehicle_update_sequence(self) -> u32 {
        self.vehicle_update_sequence
    }

    /// 返回决定涉及的等待区；决定未绑定具体 zone 时为 `None`。
    #[must_use]
    pub const fn zone(self) -> Option<WaitingZoneOrdinal> {
        self.zone
    }

    /// 返回决定的稳定 route 锚点。
    #[must_use]
    pub const fn anchor(self) -> WaitingRouteAnchor {
        self.anchor
    }

    /// 返回本拍决定结果。
    #[must_use]
    pub const fn outcome(self) -> WaitingDecisionOutcome {
        self.outcome
    }
}

/// 前保险杠被投影到 Waiting entry boundary 的原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WaitingProjectionReason {
    /// 下一等待区入口已进入本拍求值时窗，前沿先投影到其入口边界。
    EvaluationHorizon,
    /// 等待区容量不足，前沿投影到入口边界停车。
    Capacity,
    /// 等待区物理存储不足，前沿投影到入口边界停车。
    PhysicalStorage,
}

/// `despawn_vehicle` 同步回显的 Waiting membership 释放。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WaitingMembershipReleaseRecord {
    pub(crate) waiting_zone: WaitingZoneOrdinal,
    pub(crate) route_anchor: WaitingRouteAnchor,
    pub(crate) admission_sequence: u64,
}

impl WaitingMembershipReleaseRecord {
    /// 返回被释放的等待区序号。
    #[must_use]
    pub const fn waiting_zone(self) -> WaitingZoneOrdinal {
        self.waiting_zone
    }

    /// 返回 membership 的稳定 route 锚点。
    #[must_use]
    pub const fn route_anchor(self) -> WaitingRouteAnchor {
        self.route_anchor
    }

    /// 返回被释放 membership 的准入序号。
    #[must_use]
    pub const fn admission_sequence(self) -> u64 {
        self.admission_sequence
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct WaitingZoneState {
    pub occupancy: u32,
    pub next_admission_sequence: u64,
}

/// 从 membership 和 admission sequence 派生的队列两端。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct WaitingQueueEnds {
    pub head: Option<VehicleHandle>,
    pub tail: Option<VehicleHandle>,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct WaitingQueueLink {
    pub previous: Option<VehicleHandle>,
    pub next: Option<VehicleHandle>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct WaitingAdmissionClaim {
    pub vehicle: VehicleHandle,
    pub vehicle_update_sequence: u32,
    pub occurrence_index: u32,
    pub zone: WaitingZoneOrdinal,
    pub entry_hop: u32,
    pub release_hop: u32,
    pub approach_distance_mm: u32,
    pub plan_index: u32,
    pub post_step_group: u8,
    pub post_step_rank: u64,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct WaitingVehiclePlan {
    pub vehicle: VehicleHandle,
    pub vehicle_update_sequence: u32,
    pub occurrence_index: u32,
    pub zone: WaitingZoneOrdinal,
    pub maneuver_index: u32,
    pub entry_hop: u32,
    pub release_hop: u32,
    pub approach_distance_mm: u32,
    pub preview_route_edge_index: u32,
    pub decision: WaitingDecisionOutcome,
    pub stop_hop: Option<u32>,
    pub stop_zone: Option<WaitingZoneOrdinal>,
    pub stop_maneuver_index: Option<u32>,
    pub projection: Option<WaitingProjectionReason>,
    pub admission_sequence: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct WaitingStopConstraint {
    pub distance: laneflow_static_network::BoundedDistance,
    pub hop: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WaitingBindingError {
    VehicleTooLong,
    StatefulManeuverInterior,
    InvalidRoute,
    AuthorityMismatch,
    ParkingConflict,
}
