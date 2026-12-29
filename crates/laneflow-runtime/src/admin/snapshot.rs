//! 运行时快照的保存路径（#302 快照合同 §5；#512 B 部分）。
//!
//! 保存 = 固定步进安全边界上对已提交状态的**单一时点**捕获：只读
//! 已提交事实、把进程句柄解析为快照局部标识与稳定标识。派生状态
//! （信号灯色、占用索引、profile 派生车长）与禁绑字段（句柄 / 槽位 /
//! generation / 密集序号）不入快照。编码阶段只读不可变捕获，把完整
//! `WorldConfig`（含 edge/conflict 两项路线 occurrence 容量）、绑定集与逻辑状态
//! 映射到 size-prefixed `LFRS`；不回读活动 world，也不推进游标。

use laneflow_static_contract::StableId128 as ContractStableId128;
use laneflow_static_network::CanonicalNetworkOrigin;
use thiserror::Error;

pub(crate) mod handoff;

use crate::kernel::clearance::{ClearanceWindow, ClearanceWindows};
use crate::kernel::conflict::{ClearingDuty, RelativeDownstreamEnd};
use crate::{
    CommittedNetworkSource, ParkingBinding, ParkingTarget, TrafficWorld, VehicleHandle,
    VehicleStatus, WorldConfig,
};
#[cfg(test)]
use crate::{WorldConfigInput, WorldId, WorldInstallInput};

/// LFRS 容器格式版本（快照合同 §4）。
pub const SNAPSHOT_FORMAT_VERSION: u32 = 11;
/// Runtime 逻辑状态形状轴（快照合同 §2 版本轴分离）。
pub const RUNTIME_STATE_VERSION: u16 = 9;

/// 快照局部标识的起点（1..=N 分配，0 保留为非法）。
pub(crate) const FIRST_SNAPSHOT_ID: u64 = 1;

/// 快照捕获失败（#532 capture 轴错误族；`SnapshotRestoreError` 的保存侧对偶）。
///
/// 捕获只读已提交状态；失败时世界无感知（不推进游标、不改状态）。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum SnapshotCaptureError {
    /// 捕获期容量预留失败（分配压力下失败关闭，旧世界原样继续）。
    #[error("快照捕获容量预留失败")]
    ReservationFailed,
    /// 已提交 Conflict authority 不能由 reservation 级证明精确重建。
    #[error("已提交 Conflict authority 与路线证明不一致")]
    ConflictInvariantViolation,
    /// 已提交的换道状态、游标或保护与登记窗口不一致。
    #[error("已提交换道与路线或保护不一致")]
    HandoffInvariantViolation,
    /// 直算摘要经 capture 助手的归一化 scratch 超出限额（仅直算路径透传；
    /// capture 路径预算无限，不会产生本变体）。
    #[error("直算摘要归一化 scratch 超出限额")]
    LimitExceeded,
}

#[cfg(test)]
thread_local! {
    static SNAPSHOT_RESERVATIONS_BEFORE_FAILURE: core::cell::Cell<Option<usize>> =
        const { core::cell::Cell::new(None) };
}
#[cfg(test)]
crate::kernel::execution::carry_hooks!(carry_test_hooks: SNAPSHOT_RESERVATIONS_BEFORE_FAILURE);

#[cfg(test)]
struct SnapshotAllocationFailpointReset(Option<usize>);

#[cfg(test)]
impl Drop for SnapshotAllocationFailpointReset {
    fn drop(&mut self) {
        SNAPSHOT_RESERVATIONS_BEFORE_FAILURE.with(|remaining| remaining.set(self.0));
    }
}

/// 只供同线程单元测试确定性覆盖第 N 次快照轴预留失败（capture 与摘要共用
/// 一个计数器，注入点在各自模块映射为本轴错误族）。
#[cfg(test)]
pub(crate) fn with_snapshot_allocation_failure_after<T>(
    successful_reservations: usize,
    run: impl FnOnce() -> T,
) -> T {
    SNAPSHOT_RESERVATIONS_BEFORE_FAILURE.with(|remaining| {
        let _reset =
            SnapshotAllocationFailpointReset(remaining.replace(Some(successful_reservations)));
        run()
    })
}

/// 快照轴预留的注入检查：命中注入计数时返回真（不实际预留），
/// 否则递减计数。零增量预留不计入（与 staging 家族同语义）。
#[cfg(test)]
pub(crate) fn snapshot_reservation_injected_failure() -> bool {
    SNAPSHOT_RESERVATIONS_BEFORE_FAILURE.with(|remaining| match remaining.get() {
        Some(0) => true,
        Some(value) => {
            remaining.set(Some(value - 1));
            false
        }
        None => false,
    })
}

/// 快照捕获侧可失败精确预留。
fn capture_try_reserve_exact<T>(
    values: &mut Vec<T>,
    additional: usize,
) -> Result<(), SnapshotCaptureError> {
    if additional == 0 {
        return Ok(());
    }
    #[cfg(test)]
    if snapshot_reservation_injected_failure() {
        return Err(SnapshotCaptureError::ReservationFailed);
    }
    values
        .try_reserve_exact(additional)
        .map_err(|_| SnapshotCaptureError::ReservationFailed)
}

/// 句柄查表 HashMap 的可失败预留（同一注入点；`try_reserve` 按至少容量预留）。
fn capture_map_try_reserve<K, V, S>(
    map: &mut std::collections::HashMap<K, V, S>,
    capacity: usize,
) -> Result<(), SnapshotCaptureError>
where
    K: Eq + std::hash::Hash,
    S: std::hash::BuildHasher,
{
    if capacity == 0 {
        return Ok(());
    }
    #[cfg(test)]
    if snapshot_reservation_injected_failure() {
        return Err(SnapshotCaptureError::ReservationFailed);
    }
    map.try_reserve(capacity)
        .map_err(|_| SnapshotCaptureError::ReservationFailed)
}

/// 将遍历、预约和资格引用的准入 hop 解析为持久化 Gate。
fn persisted_admission_gate(
    compiled: &crate::kernel::tables::CompiledRoute,
    admission_hop: u32,
) -> Result<laneflow_static_contract::ManeuverGateOrdinal, SnapshotCaptureError> {
    compiled
        .hop_gate
        .get(usize::try_from(admission_hop).unwrap_or(usize::MAX))
        .copied()
        .flatten()
        .ok_or(SnapshotCaptureError::ConflictInvariantViolation)
}

/// 快照点已捕获的逻辑状态：编码无关的绑定集 + 全部每世界可变状态。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CapturedSnapshot {
    pub(crate) profile_set_id: laneflow_static_contract::ParticipantProfileSetId,
    pub(crate) used_profiles: Vec<UsedProfile>,
    /// 宿主指定的世界身份，从快照恢复时沿用。
    pub(crate) world_id: crate::WorldId,
    /// tick 游标。
    pub(crate) tick: u64,
    /// 时钟（`tick × fixed_delta_time_ms`，恢复侧核对）。
    pub(crate) time_ms: u64,
    /// 已应用输入命令计数。
    pub(crate) command_cursor: u64,
    /// 已提交切换事件游标（#513 C 部分 起为真实轴）。
    pub(crate) event_cursor: u64,
    /// 安装时冻结的世界配置。
    pub(crate) config: WorldConfig,
    /// 显式策略选择；规则内容由 LFCA origin 绑定。
    pub(crate) policy_selection: crate::WorldPolicySelection,
    /// 被绑定共享路网修订的 LFCA origin。
    pub(crate) origin: CanonicalNetworkOrigin,
    /// 已提交路网来源。
    pub(crate) source: CommittedNetworkSource,
    /// 路线表（快照局部 ID 按 live 槽位序规范分配）。
    pub(crate) routes: Vec<CapturedRoute>,
    /// 车辆表（快照局部 ID 按 live 槽位序规范分配）。
    pub(crate) vehicles: Vec<CapturedVehicle>,
    /// live 顺序：`snapshot_vehicle_id` 的规范排序序列（实际更新顺序，
    /// 不是局部 ID 的自然序；恢复侧核对其为活跃车辆的精确排列）。
    pub(crate) live_order: Vec<u64>,
    /// 有 member 或历史 counter 的 WaitingZone 语义状态。
    pub(crate) waiting_zones: Vec<CapturedWaitingZoneState>,
    /// 非 `NoHistory` 的 Conflict lag 行，按稳定 locator 字节序排列。
    pub(crate) conflict_lag_states: Vec<CapturedConflictLagState>,
}

/// 快照路线：局部 ID + 有序边稳定标识序列（允许重复边，ADR 0029 §6）。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CapturedRoute {
    /// 快照局部路线 ID（本快照内唯一）。
    pub(crate) snapshot_route_id: u64,
    /// 有序边稳定标识（替代 `LaneEdgeOrdinal`）。
    pub(crate) edges: Vec<ContractStableId128>,
    pub(crate) windows: Vec<handoff::CapturedHandoffWindow>,
}

/// 快照车辆：局部 ID + 局部路线引用 + 路线序列下标与一维运动状态。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CapturedVehicle {
    /// 快照局部车辆 ID（本快照内唯一）。
    pub(crate) snapshot_vehicle_id: u64,
    /// 所属快照局部路线 ID。
    pub(crate) snapshot_route_id: u64,
    /// 路线序列下标（不是路网序号）。
    pub(crate) route_edge_index: u32,
    /// 当前边进度（毫米）。
    pub(crate) progress_mm: u32,
    /// 亚毫米余数（微米）。
    pub(crate) carry_um: u16,
    /// 速度（毫米每秒）。
    pub(crate) speed_mm_s: u32,
    /// 生命周期状态。
    pub(crate) status: VehicleStatus,
    /// profile 稳定标识。
    pub(crate) profile: ContractStableId128,
    /// 参与者类别稳定标识。
    pub(crate) class: ContractStableId128,
    /// tagged parking binding；`None` 表示未绑定。
    pub(crate) parking: Option<CapturedParkingBinding>,
    /// stateful maneuver traversal。
    pub(crate) maneuver_traversal: Option<CapturedManeuverTraversal>,
    /// WaitingZone semantic membership。
    pub(crate) waiting_membership: Option<CapturedWaitingMembership>,
    /// 当前 exact Gate occurrence 的首次资格时钟。
    pub(crate) conflict_eligibility: Option<CapturedConflictEligibility>,
    /// Crossing 后仍在 Clearing 的组合资源。
    pub(crate) conflict_reservation: Option<CapturedConflictReservation>,
    pub(crate) handoffs: Vec<handoff::CapturedHandoff>,
}

/// 快照中的机动遍历阶段。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CapturedManeuverTraversalPhase {
    /// 已进入 occurrence，但尚未跨过下一道 Gate。
    PreGate,
    /// 已跨过至少一道 Gate，当前未因 release Gate 等待。
    Committed,
    /// 已到达所持 membership 的 release Gate 并等待。
    Waiting,
    /// 已 crossing，仍在持有冲突 authority 并清空 coverage。
    Clearing,
}

/// 快照中的 stateful 机动遍历：occurrence、路径与当前阶段门。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CapturedManeuverTraversal {
    pub(crate) maneuver_occurrence_index: u32,
    pub(crate) maneuver_path: ContractStableId128,
    pub(crate) phase: CapturedManeuverTraversalPhase,
    pub(crate) phase_gate: ContractStableId128,
}

/// 快照中的 WaitingZone 语义隶属。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CapturedWaitingMembership {
    pub(crate) waiting_zone: ContractStableId128,
    pub(crate) maneuver_occurrence_index: u32,
    pub(crate) entry_gate: ContractStableId128,
    pub(crate) release_gate: ContractStableId128,
    pub(crate) admission_sequence: u64,
}

/// 快照中的等待区状态：占用数与下一准入序号。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CapturedWaitingZoneState {
    pub(crate) waiting_zone: ContractStableId128,
    pub(crate) occupancy: u32,
    pub(crate) next_admission_sequence: u64,
}

/// 快照中的冲突通行段持久定位值（参与者流与冲突区稳定引用对）。
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub struct CapturedConflictPassageLocator {
    pub(crate) participant_stream: ContractStableId128,
    pub(crate) conflict_zone: ContractStableId128,
}

/// 快照中的冲突准入资格：机动锚点、occurrence 定位与首次资格刻度。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CapturedConflictEligibility {
    pub(crate) maneuver_occurrence_index: u32,
    pub(crate) maneuver_entry_route_edge_index: u32,
    pub(crate) admission_gate: ContractStableId128,
    pub(crate) conflict_occurrence_index: u32,
    pub(crate) passage: CapturedConflictPassageLocator,
    pub(crate) first_eligible_tick: u64,
}

/// 快照中的路线冲突出现记录：occurrence 下标、通行段定位值与
/// entry/clearance 位置。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CapturedConflictPassage {
    pub(crate) conflict_occurrence_index: u32,
    pub(crate) passage: CapturedConflictPassageLocator,
    pub(crate) entry_route_edge_index: u32,
    pub(crate) entry_progress_mm: u32,
    pub(crate) clearance_route_edge_index: u32,
    pub(crate) clearance_progress_mm: u32,
}

/// 快照中的一项腾让义务：负义务的车辆，以及它自己路线上的所需位置。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CapturedClearingDuty {
    pub(crate) snapshot_vehicle_id: u64,
    /// 从该车当前的 `route_edge_index` 起算。
    pub(crate) occurrence_offset: u32,
    pub(crate) progress_mm: u32,
}

/// 快照中的冲突预约，含下游授权终点、尚未兑现的腾让义务及受配时约束的清空窗口。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CapturedConflictReservation {
    pub(crate) acquired_tick: u64,
    pub(crate) maneuver_occurrence_index: u32,
    pub(crate) maneuver_entry_route_edge_index: u32,
    pub(crate) admission_gate: ContractStableId128,
    pub(crate) passages: Vec<CapturedConflictPassage>,
    pub(crate) downstream_end: RelativeDownstreamEnd,
    /// 由近及远。
    pub(crate) clearing_duties: Vec<CapturedClearingDuty>,
    // 只有受配时约束的预约才分配。原窗口在前，历次切换中更紧的窗口在后。
    clearance: Vec<ClearanceWindow>,
}

impl CapturedConflictReservation {
    pub(crate) fn clearance_windows(&self) -> Option<ClearanceWindows> {
        self.clearance.first().map(|&original| ClearanceWindows {
            original,
            tightest: self.clearance.get(1).copied(),
        })
    }

    pub(super) fn clearance_rows(&self) -> &[ClearanceWindow] {
        &self.clearance
    }

    /// 预留成功后才替换，允许修订切换的源侧投影复用已分配的行。
    pub(crate) fn set_clearance_windows(
        &mut self,
        windows: Option<ClearanceWindows>,
    ) -> Result<(), SnapshotCaptureError> {
        if let Some(windows) = windows {
            let count = 1 + usize::from(windows.tightest.is_some());
            if count > self.clearance.capacity() {
                let additional = count - self.clearance.len();
                capture_try_reserve_exact(&mut self.clearance, additional)?;
            }
            self.clearance.clear();
            self.clearance.push(windows.original);
            self.clearance.extend(windows.tightest);
        } else {
            self.clearance.clear();
        }
        Ok(())
    }
}

/// 快照中的冲突滞后状态：通行段定位值与滞后基准。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CapturedConflictLagState {
    pub(crate) passage: CapturedConflictPassageLocator,
    pub(crate) reference: crate::ConflictLagReference,
}

/// 快照中的 tagged parking target stable identity。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CapturedParkingTarget {
    /// 显式泊位空间的稳定标识。
    ExplicitSpace(ContractStableId128),
    /// 虚拟停车池所属停车设施的稳定标识。
    VirtualPool(ContractStableId128),
}

/// virtual Reserved selector 的跨修订 semantic 形态。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CapturedVirtualParkingEntry {
    pub(crate) lane_edge: ContractStableId128,
    pub(crate) progress_mm: u32,
}

/// 快照中的完整 parking binding。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CapturedParkingBinding {
    /// Reserved 绑定：停车目标与入口锚。
    Reserved {
        /// 绑定的停车目标稳定身份。
        target: CapturedParkingTarget,
        /// 停车入口所在的路线出现记录下标。
        entry_route_occurrence: u32,
        /// virtual Reserved 的入口 selector；显式泊位为 `None`。
        virtual_entry: Option<CapturedVirtualParkingEntry>,
    },
    /// Occupied 绑定：车辆占用泊位或虚拟池容量单元（虚拟占用无具体车位与
    /// 停放位姿）。
    Occupied {
        /// 绑定的停车目标稳定身份。
        target: CapturedParkingTarget,
    },
}

impl CapturedRoute {
    /// 本快照内唯一的路线局部 ID。
    #[must_use]
    pub const fn snapshot_route_id(&self) -> u64 {
        self.snapshot_route_id
    }

    /// 路线的有序 LaneEdge 稳定标识序列。
    #[must_use]
    pub fn edges(&self) -> &[ContractStableId128] {
        &self.edges
    }

    /// 已登记的横向交接窗口，按源边在本路线中的出现下标排列。
    #[must_use]
    pub fn handoff_windows(&self) -> &[crate::StableRouteHandoffWindow] {
        &self.windows
    }
}

impl CapturedVehicle {
    /// 本快照内唯一的车辆局部 ID。
    #[must_use]
    pub const fn snapshot_vehicle_id(&self) -> u64 {
        self.snapshot_vehicle_id
    }

    /// 所属路线的快照局部 ID。
    #[must_use]
    pub const fn snapshot_route_id(&self) -> u64 {
        self.snapshot_route_id
    }

    /// 当前路线边下标。
    #[must_use]
    pub const fn route_edge_index(&self) -> u32 {
        self.route_edge_index
    }

    /// 当前边进度（毫米）。
    #[must_use]
    pub const fn progress_mm(&self) -> u32 {
        self.progress_mm
    }

    /// 亚毫米余数（微米）。
    #[must_use]
    pub const fn carry_um(&self) -> u16 {
        self.carry_um
    }

    /// 当前速度（毫米每秒）。
    #[must_use]
    pub const fn speed_mm_s(&self) -> u32 {
        self.speed_mm_s
    }

    /// 生命周期状态。
    #[must_use]
    pub const fn status(&self) -> VehicleStatus {
        self.status
    }

    /// 车辆 profile 稳定标识。
    #[must_use]
    pub const fn profile(&self) -> ContractStableId128 {
        self.profile
    }

    /// 参与者类别稳定标识。
    #[must_use]
    pub const fn class(&self) -> ContractStableId128 {
        self.class
    }

    /// tagged parking binding；未绑定时为 `None`。
    #[must_use]
    pub const fn parking_binding(&self) -> Option<CapturedParkingBinding> {
        self.parking
    }

    /// 机动遍历状态；无时为 `None`。
    #[must_use]
    pub const fn maneuver_traversal(&self) -> Option<CapturedManeuverTraversal> {
        self.maneuver_traversal
    }

    /// WaitingZone 语义隶属；无时为 `None`。
    #[must_use]
    pub const fn waiting_membership(&self) -> Option<CapturedWaitingMembership> {
        self.waiting_membership
    }
}

impl CapturedManeuverTraversal {
    /// 机动 occurrence 下标。
    #[must_use]
    pub const fn maneuver_occurrence_index(self) -> u32 {
        self.maneuver_occurrence_index
    }

    /// 机动路径稳定标识。
    #[must_use]
    pub const fn maneuver_path(self) -> ContractStableId128 {
        self.maneuver_path
    }

    /// 当前遍历阶段。
    #[must_use]
    pub const fn phase(self) -> CapturedManeuverTraversalPhase {
        self.phase
    }

    /// 当前阶段门稳定标识。
    #[must_use]
    pub const fn phase_gate(self) -> ContractStableId128 {
        self.phase_gate
    }
}

impl CapturedWaitingMembership {
    /// 等待区稳定标识。
    #[must_use]
    pub const fn waiting_zone(self) -> ContractStableId128 {
        self.waiting_zone
    }

    /// 机动 occurrence 下标。
    #[must_use]
    pub const fn maneuver_occurrence_index(self) -> u32 {
        self.maneuver_occurrence_index
    }

    /// 准入机动门稳定标识。
    #[must_use]
    pub const fn entry_gate(self) -> ContractStableId128 {
        self.entry_gate
    }

    /// 放行机动门稳定标识。
    #[must_use]
    pub const fn release_gate(self) -> ContractStableId128 {
        self.release_gate
    }

    /// 准入序号。
    #[must_use]
    pub const fn admission_sequence(self) -> u64 {
        self.admission_sequence
    }
}

impl CapturedWaitingZoneState {
    /// 等待区稳定标识。
    #[must_use]
    pub const fn waiting_zone(self) -> ContractStableId128 {
        self.waiting_zone
    }

    /// 当前占用数。
    #[must_use]
    pub const fn occupancy(self) -> u32 {
        self.occupancy
    }

    /// 下一准入序号。
    #[must_use]
    pub const fn next_admission_sequence(self) -> u64 {
        self.next_admission_sequence
    }
}

/// 把不可变快照点编码为 size-prefixed `LFRS`。
///
/// 捕获与编码分离：调用方可先在固定步进安全边界调用
/// [`TrafficWorld::capture_snapshot`]，再把本函数放到后台线程。编码只映射已捕获
/// 事实，不重新读取活动 world；输出始终携带 `LFRS` file identifier。
#[must_use]
pub fn encode_lfrs(snapshot: &CapturedSnapshot) -> Vec<u8> {
    super::format_admission::encode_lfrs(snapshot)
}

impl CapturedSnapshot {
    /// 捕获时的完整配置集标识。精确回放要求该值相同，单点恢复只要求在用行相同。
    #[must_use]
    pub const fn profile_set_id(&self) -> laneflow_static_contract::ParticipantProfileSetId {
        self.profile_set_id
    }

    /// 至少被一辆存量车辆引用的车型及其内容摘要，按稳定标识升序。
    #[must_use]
    pub fn used_profiles(
        &self,
    ) -> &[(
        laneflow_static_contract::VehicleProfileId,
        laneflow_static_contract::VehicleProfileContentDigest,
    )] {
        &self.used_profiles
    }

    /// 保存时绑定的策略身份。
    #[must_use]
    pub const fn policy_selection(&self) -> crate::WorldPolicySelection {
        self.policy_selection
    }

    /// 世界身份。
    #[must_use]
    pub const fn world_id(&self) -> crate::WorldId {
        self.world_id
    }

    /// tick 游标。
    #[must_use]
    pub const fn tick(&self) -> u64 {
        self.tick
    }

    /// 时钟（毫秒）。
    #[must_use]
    pub const fn time_ms(&self) -> u64 {
        self.time_ms
    }

    /// 已应用输入命令计数。
    #[must_use]
    pub const fn command_cursor(&self) -> u64 {
        self.command_cursor
    }

    /// 已提交切换事件游标（#513 C 部分 起为真实轴）。
    #[must_use]
    pub const fn event_cursor(&self) -> u64 {
        self.event_cursor
    }

    /// 安装时冻结的世界配置。
    #[must_use]
    pub const fn config(&self) -> WorldConfig {
        self.config
    }

    /// 被绑定共享路网修订的 LFCA origin。
    #[must_use]
    pub const fn origin(&self) -> CanonicalNetworkOrigin {
        self.origin
    }

    /// 捕获的路网来源，不含外部借道转弯依据。恢复时由宿主将依据随来源重新提供。
    #[must_use]
    pub const fn source(&self) -> &CommittedNetworkSource {
        &self.source
    }

    /// 快照路线表（按局部 ID 升序）。
    #[must_use]
    pub fn routes(&self) -> &[CapturedRoute] {
        &self.routes
    }

    /// 快照车辆表（按局部 ID 升序）。
    #[must_use]
    pub fn vehicles(&self) -> &[CapturedVehicle] {
        &self.vehicles
    }

    /// live 顺序（`snapshot_vehicle_id` 序列，实际更新顺序）。
    #[must_use]
    pub fn live_order(&self) -> &[u64] {
        &self.live_order
    }

    /// 快照等待区状态表。
    #[must_use]
    pub fn waiting_zones(&self) -> &[CapturedWaitingZoneState] {
        &self.waiting_zones
    }
}

pub(crate) type UsedProfile = (
    laneflow_static_contract::VehicleProfileId,
    laneflow_static_contract::VehicleProfileContentDigest,
);

impl crate::kernel::state::WorldState {
    /// 调用方按存量车辆数预留，覆盖停放和已完成但未离场的车辆。
    pub(crate) fn collect_used_profiles(&self, rows: &mut Vec<UsedProfile>) {
        let profiles = self.binding.profiles.profile_set();
        for state in self.committed.vehicles.iter().filter_map(|slot| slot.state) {
            let profile = profiles.get(state.profile).expect("live profile is bound");
            rows.push((profile.id(), profile.content_digest()));
        }
        rows.sort_unstable_by_key(|row| row.0);
        rows.dedup_by_key(|row| row.0);
    }

    /// 所需位置的出现下标，从负义务车辆当前的 `route_edge_index` 起算。
    pub(super) fn duty_occurrence_offset(&self, duty: &ClearingDuty) -> Option<u32> {
        let vehicle = self.vehicle_state(duty.vehicle)?;
        duty.required
            .route_edge_index()
            .checked_sub(vehicle.route_edge_index)
    }

    pub(super) fn validate_snapshot_authority(&self) -> Result<(), SnapshotCaptureError> {
        let key = |h: &crate::kernel::handoff::execution::ActiveRouteHandoff| {
            (h.vehicle.index(), h.source_index)
        };
        if self
            .committed
            .handoffs
            .windows(2)
            .any(|pair| key(&pair[0]) >= key(&pair[1]))
            || !self.validate_restored_handoffs()
        {
            return Err(SnapshotCaptureError::HandoffInvariantViolation);
        }
        self.check_clearance_windows()
            .map_err(|error| match error {
                crate::ClearanceError::Allocation => SnapshotCaptureError::ReservationFailed,
                _ => SnapshotCaptureError::ConflictInvariantViolation,
            })?;
        match self.conflict_platoons_valid() {
            Ok(true) => Ok(()),
            Err(crate::kernel::conflict::ConflictAcquireError::ScratchAllocFailed) => {
                Err(SnapshotCaptureError::ReservationFailed)
            }
            _ => Err(SnapshotCaptureError::ConflictInvariantViolation),
        }
    }

    /// 在固定步进安全边界捕获快照点（快照合同 §5 单一时点）。
    ///
    /// 只读已提交状态，不改变世界、不推进游标；全部容量按计数可失败预留，
    /// 预留失败即 [`SnapshotCaptureError`]，世界无感知、宿主可直接重试。
    /// 局部标识分配规范：路线按 live 槽位序取 `1..=N`，车辆按 live 槽位序
    /// 取 `1..=M`；`live_order` 保存实际更新顺序，与局部 ID 的自然序解耦。
    ///
    /// # Errors
    ///
    /// 输出缓冲预留失败时返回 [`SnapshotCaptureError::ReservationFailed`]。
    /// 路口预约或换道保护与已提交状态不一致时，分别返回
    /// [`SnapshotCaptureError::ConflictInvariantViolation`] 或 [`SnapshotCaptureError::HandoffInvariantViolation`]。
    pub fn capture_snapshot(&self) -> Result<CapturedSnapshot, SnapshotCaptureError> {
        self.validate_snapshot_authority()?;
        let identity = self.binding.revision.identity();
        let mut capture_budget = crate::admin::snapshot_digest::NormalizationBudget::unlimited();
        let conflict_index_len = self.binding.config.vehicle_capacity() as usize;
        let mut conflict_index = Vec::new();
        capture_try_reserve_exact(&mut conflict_index, conflict_index_len)?;
        conflict_index.resize(conflict_index_len, None);
        let conflict_view = self
            .conflict_read()
            .persistence_view(&mut conflict_index)
            .ok_or(SnapshotCaptureError::ConflictInvariantViolation)?;

        // 路线：live 槽位序枚举，序号→稳定标识经 SharedIdentityIndex。
        let route_capacity = usize::try_from(self.committed.live_route_count).unwrap_or(0);
        let mut routes = Vec::new();
        let mut route_ids: Vec<(u32, u32, u64)> = Vec::new();
        capture_try_reserve_exact(&mut routes, route_capacity)?;
        capture_try_reserve_exact(&mut route_ids, route_capacity)?;
        for (slot_index, slot) in self.committed.routes.iter().enumerate() {
            if slot.compiled.is_none() {
                continue;
            }
            let handle = crate::RouteHandle::new(
                u32::try_from(slot_index).expect("route index fits u32"),
                slot.generation,
            );
            let snapshot_route_id = FIRST_SNAPSHOT_ID + routes.len() as u64;
            route_ids.push((slot.generation, handle.index(), snapshot_route_id));
            routes.push(
                self.captured_route_at(
                    identity,
                    &mut capture_budget,
                    slot_index,
                    snapshot_route_id,
                )
                .transpose()
                .expect("live route slot yields captured route")?,
            );
        }
        let mut route_id_by_handle: std::collections::HashMap<(u32, u32), u64> =
            std::collections::HashMap::new();
        capture_map_try_reserve(&mut route_id_by_handle, route_ids.len())?;
        for &(generation, index, snapshot_route_id) in &route_ids {
            route_id_by_handle.insert((generation, index), snapshot_route_id);
        }
        let route_id_for = |generation: u32, index: u32| -> u64 {
            *route_id_by_handle
                .get(&(generation, index))
                .expect("live vehicle route resolves to snapshot route id")
        };

        // 车辆：live 槽位序枚举，profile/class/parking target 解析为稳定标识。
        let mut vehicles = Vec::new();
        let mut vehicle_ids: Vec<(u32, u32, u64)> = Vec::new();
        capture_try_reserve_exact(&mut vehicles, self.committed.live_order.len())?;
        capture_try_reserve_exact(&mut vehicle_ids, self.committed.live_order.len())?;
        for (slot_index, slot) in self.committed.vehicles.iter().enumerate() {
            if slot.state.is_none() {
                continue;
            }
            let snapshot_vehicle_id = FIRST_SNAPSHOT_ID + vehicles.len() as u64;
            vehicle_ids.push((
                slot.generation,
                u32::try_from(slot_index).expect("vehicle index fits u32"),
                snapshot_vehicle_id,
            ));
            vehicles.push(
                self.captured_vehicle_at(
                    identity,
                    &conflict_view,
                    &route_id_for,
                    &mut capture_budget,
                    slot_index,
                    snapshot_vehicle_id,
                )
                .transpose()
                .expect("live vehicle slot yields captured vehicle")?,
            );
        }
        let mut vehicle_id_by_handle: std::collections::HashMap<(u32, u32), u64> =
            std::collections::HashMap::new();
        capture_map_try_reserve(&mut vehicle_id_by_handle, vehicle_ids.len())?;
        for &(generation, index, snapshot_vehicle_id) in &vehicle_ids {
            vehicle_id_by_handle.insert((generation, index), snapshot_vehicle_id);
        }
        let vehicle_id_for = |handle: VehicleHandle| -> Result<u64, SnapshotCaptureError> {
            vehicle_id_by_handle
                .get(&(handle.generation(), handle.index()))
                .copied()
                .ok_or(SnapshotCaptureError::ConflictInvariantViolation)
        };
        for owed in self
            .conflict_read()
            .duties()
            .chunk_by(|left, right| left.beneficiary == right.beneficiary)
        {
            let invalid = SnapshotCaptureError::ConflictInvariantViolation;
            let mut clearing_duties = Vec::new();
            capture_try_reserve_exact(&mut clearing_duties, owed.len())?;
            for duty in owed {
                clearing_duties.push(CapturedClearingDuty {
                    snapshot_vehicle_id: vehicle_id_for(duty.vehicle)?,
                    occurrence_offset: self.duty_occurrence_offset(duty).ok_or(invalid)?,
                    progress_mm: duty.required.progress_mm(),
                });
            }
            let index = vehicle_id_for(owed[0].beneficiary)? - FIRST_SNAPSHOT_ID;
            vehicles
                .get_mut(usize::try_from(index).map_err(|_| invalid)?)
                .and_then(|vehicle| vehicle.conflict_reservation.as_mut())
                .ok_or(invalid)?
                .clearing_duties = clearing_duties;
        }
        let mut live_order = Vec::new();
        capture_try_reserve_exact(&mut live_order, self.committed.live_order.len())?;
        for handle in &self.committed.live_order {
            live_order.push(
                *vehicle_id_by_handle
                    .get(&(handle.generation(), handle.index()))
                    .expect("live order handle resolves to snapshot vehicle id"),
            );
        }

        let waiting_state_count = self
            .committed
            .waiting_zones
            .iter()
            .filter(|state| state.occupancy != 0 || state.next_admission_sequence != 0)
            .count();
        let mut waiting_zones = Vec::new();
        capture_try_reserve_exact(&mut waiting_zones, waiting_state_count)?;
        for (index, state) in self.committed.waiting_zones.iter().copied().enumerate() {
            if state.occupancy == 0 && state.next_admission_sequence == 0 {
                continue;
            }
            let zone = laneflow_static_contract::WaitingZoneOrdinal::from_raw(
                u32::try_from(index).expect("WaitingZone index fits u32"),
            );
            waiting_zones.push(CapturedWaitingZoneState {
                waiting_zone: *identity
                    .stable_id(zone)
                    .expect("WaitingZone resolves stable id")
                    .as_untyped(),
                occupancy: state.occupancy,
                next_admission_sequence: state.next_admission_sequence,
            });
        }

        let conflict_lag_count = self.conflict_read().persisted_lag_rows().count();
        let mut conflict_lag_states = Vec::new();
        capture_try_reserve_exact(&mut conflict_lag_states, conflict_lag_count)?;
        for (address, reference) in self.conflict_read().persisted_lag_rows() {
            let locator = self
                .conflict_passage_locator(address)
                .ok_or(SnapshotCaptureError::ConflictInvariantViolation)?;
            conflict_lag_states.push(CapturedConflictLagState {
                passage: CapturedConflictPassageLocator {
                    participant_stream: *locator.participant_stream_stable_id().as_untyped(),
                    conflict_zone: *locator.conflict_zone_stable_id().as_untyped(),
                },
                reference,
            });
        }
        conflict_lag_states.sort_unstable_by_key(|state| {
            (
                state.passage.participant_stream,
                state.passage.conflict_zone,
            )
        });

        let mut used_profiles = Vec::new();
        capture_try_reserve_exact(&mut used_profiles, vehicles.len())?;
        self.collect_used_profiles(&mut used_profiles);
        // 外部依据只在安装与接管时核对，内存快照与 LFRS 都不携带它。
        let mut source = self.binding.source.try_clone()?;
        match &mut source {
            CommittedNetworkSource::Published { reference } => reference.turn_evidence = None,
            CommittedNetworkSource::Editable { diff_base, .. } => diff_base.turn_evidence = None,
        }
        Ok(CapturedSnapshot {
            profile_set_id: self.binding.profiles.profile_set().id(),
            used_profiles,
            world_id: self.binding.world_id,
            tick: self.committed.tick_index,
            time_ms: self.committed.time_ms,
            command_cursor: self.committed.command_cursor,
            event_cursor: self.committed.event_cursor,
            config: self.binding.config,
            policy_selection: self.policy_selection(),
            origin: *self.binding.revision.canonical_origin(),
            source,
            routes,
            vehicles,
            live_order,
            waiting_zones,
            conflict_lag_states,
        })
    }

    /// 从 live 路线槽位构造单条捕获记录（`capture_snapshot` 与直算摘要共用；
    /// 局部 ID 由调用方按 live 槽位序分配）。槽位无编译路线时返回 `None`。
    pub(crate) fn captured_route_at(
        &self,
        identity: &laneflow_static_network::SharedIdentityIndex,
        budget: &mut crate::admin::snapshot_digest::NormalizationBudget,
        slot_index: usize,
        snapshot_route_id: u64,
    ) -> Result<Option<CapturedRoute>, SnapshotCaptureError> {
        let Some(slot) = self.committed.routes.get(slot_index) else {
            return Ok(None);
        };
        let Some(compiled) = &slot.compiled else {
            return Ok(None);
        };
        let handle = crate::RouteHandle::new(
            u32::try_from(slot_index).expect("route index fits u32"),
            slot.generation,
        );
        let edge_ordinals = self
            .route_edges(handle)
            .expect("live route slot resolves edges");
        let mut edges: Vec<ContractStableId128> = Vec::new();
        budget
            .charge_bytes_for_reserve(
                core::mem::size_of::<ContractStableId128>(),
                edge_ordinals.len(),
            )
            .map_err(|_| SnapshotCaptureError::LimitExceeded)?;
        capture_try_reserve_exact(&mut edges, edge_ordinals.len())?;
        for ordinal in edge_ordinals {
            edges.push(
                identity
                    .stable_id(*ordinal)
                    .map(|stable| *stable.as_untyped())
                    .expect("live edge ordinal resolves to stable id"),
            );
        }
        let mut windows = handoff::capture_rows(compiled.handoff_windows().len(), budget)?;
        for &(index, binding) in compiled.handoff_windows() {
            windows.push(
                handoff::CapturedHandoffWindow::from_binding(
                    &self.binding.revision,
                    index,
                    binding,
                )
                .ok_or(SnapshotCaptureError::HandoffInvariantViolation)?,
            );
        }
        Ok(Some(CapturedRoute {
            snapshot_route_id,
            edges,
            windows,
        }))
    }

    /// 从 live 车辆槽位构造单条捕获记录（`capture_snapshot` 与直算摘要共用；
    /// 局部 ID 由调用方按 live 槽位序分配，`route_id_for` 解析所属路线的局部 ID，
    /// 其命中语义由调用方保证）。槽位无车辆时返回 `Ok(None)`；Conflict
    /// authority 不变量破坏原样透传 [`SnapshotCaptureError::ConflictInvariantViolation`]。
    ///
    /// # Panics
    ///
    /// 与 `capture_snapshot` 相同：live 状态引用的路线 / 路由 / 稳定标识无法解析时 panic
    /// （capture 合同的前提，直算摘要入口以 `catch_unwind` 捕获该 panic 并报告不变量破坏）。
    pub(crate) fn captured_vehicle_at(
        &self,
        identity: &laneflow_static_network::SharedIdentityIndex,
        conflict_view: &crate::kernel::conflict::ConflictPersistenceView<'_>,
        route_id_for: &dyn Fn(u32, u32) -> u64,
        budget: &mut crate::admin::snapshot_digest::NormalizationBudget,
        slot_index: usize,
        snapshot_vehicle_id: u64,
    ) -> Result<Option<CapturedVehicle>, SnapshotCaptureError> {
        let Some(slot) = self.committed.vehicles.get(slot_index) else {
            return Ok(None);
        };
        if slot.state.is_none() {
            return Ok(None);
        }
        let Some(state) = slot.state.as_ref() else {
            return Ok(None);
        };
        let parking = self.committed.parking.binding(state.handle).map(|binding| {
            let captured_target = |target: ParkingTarget| match target {
                ParkingTarget::ExplicitSpace(space) => CapturedParkingTarget::ExplicitSpace(
                    *identity
                        .stable_id(space)
                        .expect("parking space ordinal resolves to stable id")
                        .as_untyped(),
                ),
                ParkingTarget::VirtualPool(facility) => CapturedParkingTarget::VirtualPool(
                    *identity
                        .stable_id(facility)
                        .expect("parking facility ordinal resolves to stable id")
                        .as_untyped(),
                ),
            };
            match binding {
                ParkingBinding::Reserved(reservation) => {
                    let virtual_entry = match reservation.target() {
                        ParkingTarget::ExplicitSpace(_) => None,
                        ParkingTarget::VirtualPool(facility) => {
                            let selector = reservation
                                .virtual_entry_selector()
                                .expect("virtual reservation has selector");
                            let facility_view = self
                                .binding
                                .revision
                                .traffic()
                                .relations()
                                .parking_facility(facility)
                                .expect("bound parking facility exists");
                            let anchor = facility_view
                                .virtual_entries()
                                .get(selector.index())
                                .expect("bound virtual selector exists");
                            Some(CapturedVirtualParkingEntry {
                                lane_edge: *identity
                                    .stable_id(anchor.lane_edge())
                                    .expect("parking anchor edge resolves to stable id")
                                    .as_untyped(),
                                progress_mm: anchor.progress_mm(),
                            })
                        }
                    };
                    CapturedParkingBinding::Reserved {
                        target: captured_target(reservation.target()),
                        entry_route_occurrence: reservation.entry_route_occurrence(),
                        virtual_entry,
                    }
                }
                ParkingBinding::Occupied(target) => CapturedParkingBinding::Occupied {
                    target: captured_target(target),
                },
            }
        });
        let maneuver_traversal = state
            .maneuver_traversal
            .map(
                |traversal| -> Result<CapturedManeuverTraversal, SnapshotCaptureError> {
                    let compiled = self
                        .compiled_route(state.route)
                        .expect("live traversal route exists");
                    let maneuver = compiled
                        .maneuvers
                        .get(traversal.maneuver_occurrence_index as usize)
                        .expect("live traversal occurrence exists");
                    let (phase, phase_hop) = match traversal.phase {
                        crate::ManeuverTraversalPhase::PreGate { next_gate_hop } => {
                            (CapturedManeuverTraversalPhase::PreGate, next_gate_hop)
                        }
                        crate::ManeuverTraversalPhase::Committed {
                            last_crossed_gate_hop,
                        } => (
                            CapturedManeuverTraversalPhase::Committed,
                            last_crossed_gate_hop,
                        ),
                        crate::ManeuverTraversalPhase::Waiting { release_gate_hop } => {
                            (CapturedManeuverTraversalPhase::Waiting, release_gate_hop)
                        }
                        crate::ManeuverTraversalPhase::Clearing { admission_gate_hop } => {
                            (CapturedManeuverTraversalPhase::Clearing, admission_gate_hop)
                        }
                    };
                    let gate = persisted_admission_gate(compiled, phase_hop)?;
                    Ok(CapturedManeuverTraversal {
                        maneuver_occurrence_index: traversal.maneuver_occurrence_index,
                        maneuver_path: *identity
                            .stable_id(maneuver.path)
                            .expect("maneuver path resolves stable id")
                            .as_untyped(),
                        phase,
                        phase_gate: *identity
                            .stable_id(gate)
                            .expect("maneuver Gate resolves stable id")
                            .as_untyped(),
                    })
                },
            )
            .transpose()?;
        let waiting_membership = state.waiting_membership.map(|membership| {
            let traversal = state
                .maneuver_traversal
                .expect("Waiting membership has traversal");
            let compiled = self
                .compiled_route(state.route)
                .expect("live membership route exists");
            let occurrence = compiled
                .waiting
                .iter()
                .find(|occurrence| {
                    occurrence.maneuver_index == traversal.maneuver_occurrence_index
                        && occurrence.zone == membership.waiting_zone
                        && occurrence.release_hop == membership.release_hop
                })
                .expect("Waiting membership resolves occurrence");
            let entry_gate = compiled.hop_gate[occurrence.entry_hop as usize]
                .expect("Waiting entry hop resolves Gate");
            let release_gate = compiled.hop_gate[occurrence.release_hop as usize]
                .expect("Waiting release hop resolves Gate");
            CapturedWaitingMembership {
                waiting_zone: *identity
                    .stable_id(membership.waiting_zone)
                    .expect("WaitingZone resolves stable id")
                    .as_untyped(),
                maneuver_occurrence_index: traversal.maneuver_occurrence_index,
                entry_gate: *identity
                    .stable_id(entry_gate)
                    .expect("Waiting entry Gate resolves stable id")
                    .as_untyped(),
                release_gate: *identity
                    .stable_id(release_gate)
                    .expect("Waiting release Gate resolves stable id")
                    .as_untyped(),
                admission_sequence: membership.admission_sequence,
            }
        });
        let stable_passage =
            |locator: crate::ConflictPassageLocator| CapturedConflictPassageLocator {
                participant_stream: *locator.participant_stream_stable_id().as_untyped(),
                conflict_zone: *locator.conflict_zone_stable_id().as_untyped(),
            };
        let conflict_eligibility = self
            .committed
            .conflict_eligibility
            .get(slot_index)
            .copied()
            .flatten()
            .map(
                |eligibility| -> Result<CapturedConflictEligibility, SnapshotCaptureError> {
                    let locator = eligibility.locator();
                    let compiled = self
                        .compiled_route(state.route)
                        .expect("eligible vehicle route exists");
                    let maneuver = compiled
                        .maneuvers
                        .get(locator.maneuver_occurrence_index() as usize)
                        .expect("eligible maneuver occurrence exists");
                    let gate = persisted_admission_gate(compiled, locator.admission_gate_hop())?;
                    Ok(CapturedConflictEligibility {
                        maneuver_occurrence_index: locator.maneuver_occurrence_index(),
                        maneuver_entry_route_edge_index: maneuver.entry_route_edge_index,
                        admission_gate: *identity
                            .stable_id(gate)
                            .expect("eligible Gate resolves stable id")
                            .as_untyped(),
                        conflict_occurrence_index: locator.conflict_occurrence_index(),
                        passage: stable_passage(locator.stable_locator()),
                        first_eligible_tick: eligibility.first_eligible_tick(),
                    })
                },
            )
            .transpose()?;
        let conflict_reservation = match conflict_view.authority(state.handle) {
            None => None,
            Some(authority) => {
                let reservation = authority.reservation;
                let compiled = self
                    .compiled_route(state.route)
                    .expect("reservation route exists");
                let range = reservation.passage_range();
                let maneuver = compiled
                    .maneuvers
                    .get(range.maneuver_occurrence_index() as usize)
                    .expect("reservation maneuver occurrence exists");
                let gate = persisted_admission_gate(compiled, range.admission_gate_hop())?;
                let mut passages = Vec::new();
                budget
                    .charge_bytes_for_reserve(
                        core::mem::size_of::<CapturedConflictPassage>(),
                        usize::try_from(range.passage_count()).expect("passage count fits usize"),
                    )
                    .map_err(|_| SnapshotCaptureError::LimitExceeded)?;
                capture_try_reserve_exact(
                    &mut passages,
                    usize::try_from(range.passage_count()).expect("passage count fits usize"),
                )?;
                let passage_end = range
                    .first_conflict_occurrence_index()
                    .checked_add(range.passage_count())
                    .expect("validated reservation passage range");
                for conflict_occurrence_index in
                    range.first_conflict_occurrence_index()..passage_end
                {
                    let occurrence = compiled
                        .conflicts
                        .get(conflict_occurrence_index as usize)
                        .expect("reservation occurrence exists");
                    let locator = self
                        .conflict_passage_occurrence_locator(state.route, conflict_occurrence_index)
                        .expect("reservation occurrence resolves locator");
                    passages.push(CapturedConflictPassage {
                        conflict_occurrence_index,
                        passage: stable_passage(locator.stable_locator()),
                        entry_route_edge_index: occurrence.entry.route_edge_index,
                        entry_progress_mm: occurrence.entry.progress_mm,
                        clearance_route_edge_index: occurrence.clearance.route_edge_index,
                        clearance_progress_mm: occurrence.clearance.progress_mm,
                    });
                }
                let mut committed_downstream = Vec::new();
                budget
                    .charge_bytes_for_reserve(
                        core::mem::size_of::<crate::DownstreamInterval>(),
                        reservation.downstream_claim_count() as usize,
                    )
                    .map_err(|_| SnapshotCaptureError::LimitExceeded)?;
                capture_try_reserve_exact(
                    &mut committed_downstream,
                    reservation.downstream_claim_count() as usize,
                )?;
                for claim in authority.downstream_claims() {
                    committed_downstream.push(claim.interval);
                }
                let mut derived_downstream = Vec::new();
                let downstream_plan = self
                    .reservation_downstream_claim_plan_to(
                        range,
                        *state,
                        reservation.downstream_target(),
                    )
                    .map_err(|_| SnapshotCaptureError::ConflictInvariantViolation)?;
                budget
                    .charge_bytes_for_reserve(
                        core::mem::size_of::<crate::DownstreamInterval>(),
                        downstream_plan.raw_interval_capacity(),
                    )
                    .map_err(|_| SnapshotCaptureError::LimitExceeded)?;
                capture_try_reserve_exact(
                    &mut derived_downstream,
                    downstream_plan.raw_interval_capacity(),
                )?;
                self.derive_reservation_downstream_claims_from_plan(
                    downstream_plan,
                    &mut derived_downstream,
                )
                .map_err(|_| SnapshotCaptureError::ConflictInvariantViolation)?;
                if committed_downstream != derived_downstream
                    || authority
                        .downstream_claims()
                        .any(|claim| claim.follower_gap_mm != downstream_plan.gap_mm())
                {
                    return Err(SnapshotCaptureError::ConflictInvariantViolation);
                }
                let mut captured = CapturedConflictReservation {
                    acquired_tick: reservation.acquired_tick(),
                    maneuver_occurrence_index: range.maneuver_occurrence_index(),
                    maneuver_entry_route_edge_index: maneuver.entry_route_edge_index,
                    admission_gate: *identity
                        .stable_id(gate)
                        .expect("reservation Gate resolves stable id")
                        .as_untyped(),
                    passages,
                    downstream_end: RelativeDownstreamEnd::from_range(
                        compiled,
                        range,
                        reservation.downstream_target(),
                    )
                    .ok_or(SnapshotCaptureError::ConflictInvariantViolation)?,
                    // 引用其他车辆，由调用方在全部局部标识确定以后填写。
                    clearing_duties: Vec::new(),
                    clearance: Vec::new(),
                };
                if let Some(windows) = self.clearance_windows(state.handle) {
                    budget
                        .charge_bytes_for_reserve(
                            size_of::<ClearanceWindow>(),
                            1 + usize::from(windows.tightest.is_some()),
                        )
                        .map_err(|_| SnapshotCaptureError::LimitExceeded)?;
                    captured.set_clearance_windows(Some(windows))?;
                }
                Some(captured)
            }
        };
        Ok(Some(CapturedVehicle {
            snapshot_vehicle_id,
            snapshot_route_id: route_id_for(state.route.generation(), state.route.index()),
            route_edge_index: state.route_edge_index,
            progress_mm: state.progress_mm,
            carry_um: state.carry_um,
            speed_mm_s: state.speed_mm_s,
            status: state.status,
            profile: *self
                .binding
                .profiles
                .profile_set()
                .get(state.profile)
                .map(laneflow_static_network::CheckedVehicleProfile::id)
                .expect("live profile ordinal resolves to stable id")
                .as_untyped(),
            class: *identity
                .stable_id(state.class)
                .expect("live class ordinal resolves to stable id")
                .as_untyped(),
            parking,
            maneuver_traversal,
            waiting_membership,
            conflict_eligibility,
            conflict_reservation,
            handoffs: self.capture_handoffs_for(state.handle, budget)?,
        }))
    }
}

impl TrafficWorld {
    /// 在固定步进安全边界捕获快照点（快照合同 §5 单一时点）。
    ///
    /// 只读已提交状态，不改变世界、不推进游标；全部容量按计数可失败预留，
    /// 预留失败即 [`SnapshotCaptureError`]，世界无感知、宿主可直接重试。
    /// 局部标识分配规范：路线按 live 槽位序取 `1..=N`，车辆按 live 槽位序
    /// 取 `1..=M`；`live_order` 保存实际更新顺序，与局部 ID 的自然序解耦。
    ///
    /// # Errors
    ///
    /// 输出缓冲预留失败时返回 [`SnapshotCaptureError::ReservationFailed`]。
    /// 路口预约或换道保护与已提交状态不一致时，分别返回
    /// [`SnapshotCaptureError::ConflictInvariantViolation`] 或 [`SnapshotCaptureError::HandoffInvariantViolation`]。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    pub fn capture_snapshot(&self) -> Result<CapturedSnapshot, SnapshotCaptureError> {
        self.execution.assert_usable();
        self.state.capture_snapshot()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admin::cutover::tests::transaction_tests::world_with_vehicle;
    use crate::{ParkedVehicleSpawnInput, ParkingTarget, RouteRegisterInput, TickInput};
    use laneflow_runtime_snapshot_wire::generated::lane_flow::runtime_snapshot::v11 as wire;

    #[test]
    fn capture_binds_cursors_config_and_origin() {
        let (world, _, _) = world_with_vehicle(true);
        let snapshot = world.capture_snapshot().expect("capture");
        assert_eq!(snapshot.world_id(), crate::WorldId::new(1));
        assert_eq!(snapshot.tick(), 0);
        assert_eq!(snapshot.time_ms(), 0);
        assert_eq!(snapshot.command_cursor(), 2);
        assert_eq!(snapshot.event_cursor(), 0);
        assert_eq!(snapshot.config(), world.config());
        assert_eq!(snapshot.origin(), *world.revision().canonical_origin());
        assert_eq!(snapshot.source(), world.committed_source());
    }

    #[test]
    fn capture_resolves_routes_vehicles_and_live_order() {
        let (mut world, route, vehicle) = world_with_vehicle(true);
        world.step(TickInput::new(100)).expect("step");
        // parked spawn 不占车道，因此可与现有 Active 的 route cursor 相同。
        let space = laneflow_static_contract::ParkingSpaceOrdinal::from_raw(0);
        let vehicle_2 = world
            .spawn_parked_vehicle(
                ParkedVehicleSpawnInput::new(
                    laneflow_static_contract::VehicleProfileOrdinal::from_raw(0),
                    route,
                    0,
                    1_000,
                ),
                ParkingTarget::ExplicitSpace(space),
            )
            .expect("spawn parked")
            .vehicle;

        let snapshot = world.capture_snapshot().expect("capture");
        // 路线：单条，局部 ID 1，边序解析为稳定标识。
        assert_eq!(snapshot.routes().len(), 1);
        assert_eq!(snapshot.routes()[0].snapshot_route_id, 1);
        let revision = world.revision();
        let identity = revision.identity();
        let expected_edges: Vec<ContractStableId128> = world
            .route_edges(route)
            .expect("route")
            .iter()
            .map(|ordinal| *identity.stable_id(*ordinal).expect("edge").as_untyped())
            .collect();
        assert_eq!(snapshot.routes()[0].edges, expected_edges);

        // 车辆：两辆，局部 ID 按槽位序 1、2；停车绑定在 parked spawn 上。
        assert_eq!(snapshot.vehicles().len(), 2);
        let [first, second] = snapshot.vehicles() else {
            unreachable!("两辆车");
        };
        assert_eq!(first.snapshot_vehicle_id, 1);
        assert_eq!(second.snapshot_vehicle_id, 2);
        assert_eq!(first.snapshot_route_id, 1);
        assert_eq!(second.snapshot_route_id, 1);
        assert!(first.parking.is_none());
        assert!(second.parking.is_some());
        assert_eq!(first.status, VehicleStatus::Active);
        assert_eq!(second.status, VehicleStatus::Parked);
        assert_eq!(
            second.parking,
            Some(CapturedParkingBinding::Occupied {
                target: CapturedParkingTarget::ExplicitSpace(
                    *identity.stable_id(space).expect("space").as_untyped(),
                ),
            })
        );
        let state = world.vehicle(vehicle).expect("vehicle");
        assert_eq!(first.route_edge_index, state.route_edge_index());
        assert_eq!(first.progress_mm, state.progress_mm());
        assert_eq!(first.speed_mm_s, state.speed_mm_s());
        assert_eq!(world.vehicle(vehicle_2).expect("parked").speed_mm_s(), 0);

        // live 顺序 = 实际更新顺序（先 1 后 2），不是槽位自然序的重复声明。
        assert_eq!(snapshot.live_order(), &[1, 2]);
    }

    #[test]
    fn capture_is_deterministic_and_side_effect_free() {
        let (mut world, _, _) = world_with_vehicle(true);
        world.step(TickInput::new(100)).expect("step");
        let before_cursor = world.command_cursor();
        let first = world.capture_snapshot().expect("capture");
        let second = world.capture_snapshot().expect("capture");
        assert_eq!(first, second);
        assert_eq!(world.command_cursor(), before_cursor);
        // 捕获后世界照常步进：单一时点捕获不持借用、不改状态。
        world.step(TickInput::new(100)).expect("step after capture");
        assert_eq!(world.command_cursor(), before_cursor);
    }

    #[test]
    fn capture_reservation_failure_fails_closed_and_is_retryable() {
        // #532：捕获的每个预留注入点都失败关闭——世界无感知，清点后
        // 重试得到同一快照（save 路径的失败关闭由 capture 侧承载）。
        let (mut world, _, _) = world_with_vehicle(true);
        world.step(TickInput::new(100)).expect("step");
        let baseline = world.capture_snapshot().expect("baseline capture");
        let baseline_bytes = encode_lfrs(&baseline);
        let before_cursor = world.command_cursor();
        for fail_after in 0..10 {
            let failed =
                with_snapshot_allocation_failure_after(fail_after, || world.capture_snapshot());
            assert_eq!(
                failed,
                Err(SnapshotCaptureError::ReservationFailed),
                "fail_after={fail_after}"
            );
            assert_eq!(world.command_cursor(), before_cursor);
        }
        let retried = world.capture_snapshot().expect("retry after clearing");
        assert_eq!(retried, baseline);
        assert_eq!(encode_lfrs(&retried), baseline_bytes);
    }

    #[test]
    fn conflict_capture_routes_every_scratch_reservation_through_capture_axis() {
        let (world, _) = crate::admin::format_admission::tests::world_with_conflict_reservation();
        let baseline = world.capture_snapshot().expect("baseline Conflict capture");
        let baseline_bytes = encode_lfrs(&baseline);
        let mut fail_after = 0;
        loop {
            let result =
                with_snapshot_allocation_failure_after(fail_after, || world.capture_snapshot());
            match result {
                Err(error) => assert_eq!(
                    error,
                    SnapshotCaptureError::ReservationFailed,
                    "Conflict capture allocation {fail_after}"
                ),
                Ok(captured) => {
                    assert_eq!(captured, baseline);
                    assert_eq!(encode_lfrs(&captured), baseline_bytes);
                    assert!(fail_after > 10, "Conflict capture exercised extra scratch");
                    break;
                }
            }
            fail_after += 1;
            assert!(fail_after < 64, "capture allocation enumeration terminates");
        }
    }

    #[test]
    fn encode_lfrs_maps_the_complete_captured_binding_and_state() {
        let (mut world, route, vehicle) = world_with_vehicle(true);
        world.step(TickInput::new(100)).expect("step");
        let space = laneflow_static_contract::ParkingSpaceOrdinal::from_raw(0);
        world
            .spawn_parked_vehicle(
                ParkedVehicleSpawnInput::new(
                    laneflow_static_contract::VehicleProfileOrdinal::from_raw(0),
                    route,
                    0,
                    1_000,
                ),
                ParkingTarget::ExplicitSpace(space),
            )
            .expect("spawn parked");
        let snapshot = world.capture_snapshot().expect("capture");

        let bytes = encode_lfrs(&snapshot);
        assert_eq!(bytes, encode_lfrs(&snapshot));
        assert!(wire::runtime_snapshot_size_prefixed_buffer_has_identifier(
            &bytes
        ));
        let prefixed_len = u32::from_le_bytes(bytes[..4].try_into().expect("size prefix"));
        assert_eq!(
            usize::try_from(prefixed_len).expect("usize"),
            bytes.len() - 4
        );
        let root = wire::size_prefixed_root_as_runtime_snapshot(&bytes).expect("verified LFRS");

        assert_eq!(root.format_version(), SNAPSHOT_FORMAT_VERSION);
        assert_eq!(root.runtime_state_version(), RUNTIME_STATE_VERSION);
        assert_eq!(root.world_id(), snapshot.world_id().get());
        assert_eq!(root.tick(), snapshot.tick());
        assert_eq!(root.time_ms(), snapshot.time_ms());
        assert_eq!(root.command_cursor(), snapshot.command_cursor());
        assert_eq!(root.event_cursor(), snapshot.event_cursor());

        let config = root.world_config();
        assert_eq!(
            config.vehicle_capacity(),
            snapshot.config().vehicle_capacity()
        );
        assert_eq!(config.route_capacity(), snapshot.config().route_capacity());
        assert_eq!(
            config.route_edge_occurrence_capacity(),
            snapshot.config().route_edge_occurrence_capacity()
        );
        assert_eq!(
            config.route_conflict_occurrence_capacity(),
            snapshot.config().route_conflict_occurrence_capacity()
        );
        assert_eq!(
            config.fixed_delta_time_ms(),
            snapshot.config().fixed_delta_time_ms()
        );

        let origin = snapshot.origin();
        assert_eq!(
            root.network_revision().expect("network revision").0,
            *origin.network_revision().as_digest().as_bytes()
        );
        assert_eq!(
            root.lfca_artifact_digest().expect("artifact digest").0,
            *origin.canonical_artifact_digest().as_bytes()
        );
        assert_eq!(
            root.lfca_artifact_byte_length(),
            origin.canonical_artifact_byte_length().get()
        );
        let expected_contracts = origin.static_contract_versions();
        let contracts = root.static_contract_versions().expect("contract versions");
        assert_eq!(
            contracts.canonical_format_version(),
            expected_contracts.canonical_format_version()
        );
        assert_eq!(
            contracts.identity_encoding_version(),
            expected_contracts.identity_encoding_version()
        );
        assert_eq!(
            contracts.identity_registry_revision(),
            expected_contracts.identity_registry_revision()
        );
        assert_eq!(
            contracts.network_revision_derivation_version(),
            expected_contracts.network_revision_derivation_version()
        );
        assert_eq!(
            contracts.constraint_contract_version(),
            expected_contracts.constraint_contract_version()
        );
        assert_eq!(
            contracts.static_execution_contract_version(),
            expected_contracts.static_execution_contract_version()
        );

        let CommittedNetworkSource::Published { reference } = snapshot.source() else {
            panic!("测试世界为发布来源");
        };
        assert_eq!(root.source_kind(), wire::SourceKind::Published);
        let published = root.source_published().expect("published source");
        assert_eq!(published.asset_key(), reference.asset_key());
        assert_eq!(
            published.artifact_digest().expect("source digest").0,
            *reference.canonical_artifact_digest().as_bytes()
        );
        assert_eq!(
            published.artifact_byte_length(),
            reference.canonical_artifact_byte_length().get()
        );
        assert_eq!(
            published.network_revision().expect("source revision").0,
            *reference.network_revision().as_digest().as_bytes()
        );

        let routes = root.routes();
        assert_eq!(routes.len(), snapshot.routes().len());
        for (index, captured_route) in snapshot.routes().iter().enumerate() {
            let route = routes.get(index);
            assert_eq!(route.snapshot_route_id(), captured_route.snapshot_route_id);
            assert_eq!(route.edges().len(), captured_route.edges.len());
            for (wire_edge, captured_edge) in route.edges().iter().zip(captured_route.edges.iter())
            {
                assert_eq!(wire_edge.0, *captured_edge.as_bytes());
            }
        }

        let vehicles = root.vehicles();
        assert_eq!(vehicles.len(), snapshot.vehicles().len());
        for (index, captured) in snapshot.vehicles().iter().enumerate() {
            let vehicle = vehicles.get(index);
            assert_eq!(vehicle.snapshot_vehicle_id(), captured.snapshot_vehicle_id);
            assert_eq!(vehicle.snapshot_route_id(), captured.snapshot_route_id);
            assert_eq!(vehicle.route_edge_index(), captured.route_edge_index);
            assert_eq!(vehicle.progress_mm(), captured.progress_mm);
            assert_eq!(vehicle.carry_um(), captured.carry_um);
            assert_eq!(vehicle.speed_mm_s(), captured.speed_mm_s);
            let expected_status = match captured.status {
                VehicleStatus::Active => wire::VehicleStatusKind::Active,
                VehicleStatus::Parked => wire::VehicleStatusKind::Parked,
                VehicleStatus::Completed => wire::VehicleStatusKind::Completed,
            };
            assert_eq!(vehicle.status(), expected_status);
            assert_eq!(
                vehicle.profile().expect("profile stable id").0,
                *captured.profile.as_bytes()
            );
            assert_eq!(
                vehicle.class().expect("class stable id").0,
                *captured.class.as_bytes()
            );
            match captured.parking {
                None => assert!(vehicle.parking().is_none()),
                Some(CapturedParkingBinding::Occupied { target }) => {
                    let parking = vehicle.parking().expect("occupied parking binding");
                    assert_eq!(parking.state(), wire::ParkingBindingStateKind::Occupied);
                    let (expected_kind, expected_target) = match target {
                        CapturedParkingTarget::ExplicitSpace(stable) => {
                            (wire::ParkingTargetKind::ExplicitSpace, stable)
                        }
                        CapturedParkingTarget::VirtualPool(stable) => {
                            (wire::ParkingTargetKind::VirtualPool, stable)
                        }
                    };
                    assert_eq!(parking.target_kind(), expected_kind);
                    assert_eq!(
                        parking.target().expect("parking target").0,
                        *expected_target.as_bytes()
                    );
                }
                Some(CapturedParkingBinding::Reserved { .. }) => {
                    panic!("fixture vehicle is occupied, not reserved")
                }
            }
        }
        assert_eq!(vehicles.get(0).status(), wire::VehicleStatusKind::Active);
        assert_eq!(vehicles.get(1).status(), wire::VehicleStatusKind::Parked);
        assert_eq!(
            snapshot.live_order(),
            root.live_order().iter().collect::<Vec<_>>().as_slice()
        );
        assert_eq!(
            world.vehicle(vehicle).expect("active").status(),
            VehicleStatus::Active
        );
    }

    #[test]
    fn encode_lfrs_keeps_required_empty_state_vectors() {
        let root_revision = crate::admin::cutover::tests::transaction_tests::revision(true);
        let origin = *root_revision.canonical_origin();
        let world = TrafficWorld::install(WorldInstallInput {
            profiles: laneflow_synth_generator::test_profiles::portable(&root_revision),
            revision: std::sync::Arc::clone(&root_revision),
            config: WorldConfig::try_new(WorldConfigInput {
                vehicle_capacity: 8,
                route_capacity: 4,
                route_edge_occurrence_capacity: 1_024,
                route_conflict_occurrence_capacity: 1_024,
                fixed_delta_time_ms: 100,
            })
            .expect("有效的交通配置"),
            execution: crate::ExecutionConfig::new(std::num::NonZeroU32::MIN),
            source: crate::admin::cutover::tests::transaction_tests::source_for(
                origin,
                "fixture://empty-snapshot",
            ),
            world_id: WorldId::new(9),
            policy_selection: crate::test_policy::selection(&root_revision),
        })
        .expect("install");
        let bytes = encode_lfrs(&world.capture_snapshot().expect("capture"));
        let root = wire::size_prefixed_root_as_runtime_snapshot(&bytes).expect("verified LFRS");
        assert!(root.routes().is_empty());
        assert!(root.vehicles().is_empty());
        assert!(root.live_order().is_empty());
    }

    #[test]
    fn capture_survives_route_slot_reuse() {
        let (mut world, route, _) = world_with_vehicle(true);
        // 追加一条无车路线再移除，槽位回收后重新注册：局部 ID 仍按
        // live 槽位序稠密分配，不受槽位复用影响。
        let second = world
            .register_route(RouteRegisterInput::new(
                world.route_edges(route).expect("route").to_vec(),
            ))
            .expect("register second");
        world.remove_route(second).expect("remove unused route");
        let third = world
            .register_route(RouteRegisterInput::new(
                world.route_edges(route).expect("route").to_vec(),
            ))
            .expect("register third");
        let _ = third;
        let snapshot = world.capture_snapshot().expect("capture");
        assert_eq!(snapshot.routes().len(), 2);
        assert_eq!(snapshot.routes()[0].snapshot_route_id, 1);
        assert_eq!(snapshot.routes()[1].snapshot_route_id, 2);
    }
}
