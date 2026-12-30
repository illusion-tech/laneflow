use super::downstream::{DownstreamInterval, DownstreamRoutePoint};
use super::model::{ApproachFrontierCell, ConflictLagReference, ConflictPassageAddress};
#[cfg(test)]
use super::*;
#[cfg(any(test, feature = "execution-evidence"))]
use super::{retained_slice_bytes, retained_vec_bytes};
use crate::{RouteHandle, VehicleHandle};
use laneflow_static_contract::WaitingZoneOrdinal;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct OwnedDownstreamClaim {
    pub(super) owner: VehicleHandle,
    pub(super) follower_gap_mm: u32,
    pub(super) interval: DownstreamInterval,
    pub(super) serial: u64,
}

/// 一项尚未兑现的腾让义务：`vehicle` 须驶到 `required`，`beneficiary` 才能清空（联合设计 §6.11）。
///
/// 授权时确定，随受益者的预约提交和释放，此后只结束或随路线换算，不重算。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ClearingDuty {
    pub(crate) beneficiary: VehicleHandle,
    pub(crate) vehicle: VehicleHandle,
    /// `vehicle` 的车头须到达的位置，以它自己的路线表示，余数为零。
    pub(crate) required: DownstreamRoutePoint,
}

/// `duties` 中同一受益者的各项，由近及远。
pub(super) fn duties_of(duties: &[ClearingDuty], beneficiary: VehicleHandle) -> &[ClearingDuty] {
    let slot = |duty: &ClearingDuty| duty.beneficiary.index();
    let start = duties.partition_point(|duty| slot(duty) < beneficiary.index());
    let count = duties[start..].partition_point(|duty| slot(duty) == beneficiary.index());
    &duties[start..start + count]
}

/// snapshot/cutover 边界只读取的已提交 downstream claim。
///
/// `serial` 是仲裁器内部连接值，不通过此类型离开进程。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PersistedDownstreamClaim {
    pub(crate) follower_gap_mm: u32,
    pub(crate) interval: DownstreamInterval,
}

/// 冷路径为每个 live vehicle 建立的 committed Conflict 直接索引。
///
/// 调用方负责按 `vehicle_capacity` 预留这张临时表，使 snapshot/cutover 的
/// 分配失败仍归入各自错误轴；arbiter 只在线性扫描中填充并验证它。
#[derive(Clone, Copy, Debug)]
pub(crate) struct CommittedConflictIndexEntry {
    pub(super) reservation: ConflictReservation,
    pub(super) downstream_start: usize,
    pub(super) downstream_count: usize,
}

/// 一份 committed reservation 及其连续 downstream claims 的只读视图。
pub(crate) struct PersistedConflictAuthority<'a> {
    pub(crate) reservation: ConflictReservation,
    pub(super) downstream: &'a [OwnedDownstreamClaim],
    /// 尚未兑现的腾让义务，由近及远。
    pub(crate) duties: &'a [ClearingDuty],
}

impl PersistedConflictAuthority<'_> {
    /// 以剥离内部 serial 的持久化形式逐个返回已提交 downstream claim。
    pub(crate) fn downstream_claims(
        &self,
    ) -> impl ExactSizeIterator<Item = PersistedDownstreamClaim> + '_ {
        self.downstream
            .iter()
            .map(|claim| PersistedDownstreamClaim {
                follower_gap_mm: claim.follower_gap_mm,
                interval: claim.interval,
            })
    }
}

/// snapshot/cutover 共用的 committed Conflict 批量视图。
///
/// 构建成本为 `O(vehicle_capacity + reservations + downstream_claims)`；随后按
/// `VehicleHandle` 读取 reservation 与 claims 都是 `O(1 + owner_claims)`，读取腾让义务另按总项数二分。
pub(crate) struct ConflictPersistenceView<'a> {
    pub(super) downstream: &'a [OwnedDownstreamClaim],
    pub(super) duties: &'a [ClearingDuty],
    pub(super) index: &'a [Option<CommittedConflictIndexEntry>],
}

impl ConflictPersistenceView<'_> {
    /// 按 owner 读取其已提交 reservation 与连续 downstream claims 的只读视图。
    pub(crate) fn authority(&self, owner: VehicleHandle) -> Option<PersistedConflictAuthority<'_>> {
        let entry = self.index.get(owner.index() as usize).copied().flatten()?;
        if entry.reservation.owner != owner {
            return None;
        }
        let end = entry.downstream_start.checked_add(entry.downstream_count)?;
        let downstream = self.downstream.get(entry.downstream_start..end)?;
        Some(PersistedConflictAuthority {
            reservation: entry.reservation,
            downstream,
            duties: duties_of(self.duties, owner),
        })
    }
}

/// restore/cutover 已由车辆位姿与 passage 锚点重建的 cell 阶段。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct RestoredConflictCell {
    pub(crate) address: ConflictPassageAddress,
    pub(crate) occupant: bool,
    pub(crate) cleared: bool,
}

/// restore/cutover 在未发布 staging world 中重建的一份完整 reservation 输入。
pub(crate) struct RestoredConflictReservation<'a> {
    pub(crate) follower_gap_mm: u32,
    pub(crate) acquired_tick: u64,
    pub(crate) downstream_target: DownstreamRoutePoint,
    pub(crate) passage_range: ConflictPassageRange,
    pub(crate) cells: &'a [RestoredConflictCell],
    pub(crate) downstream: &'a [DownstreamInterval],
    /// 以这份预约为受益者的腾让义务，由近及远。
    pub(crate) duties: &'a [ClearingDuty],
}

/// 组合资源 preflight 的 normal no-grant 原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConflictResourceNoGrant {
    /// 组合资源依赖在 Waiting 依赖图中成环。
    WaitingCycle,
    /// 冲突 zone/cell 已被其它 owner 占用或提交。
    ConflictOccupied,
    /// 无法派生下游 claim：清空目标越过路线存储上界、前方车辆间隙不足，或
    /// 目标位于下一 Gate/等待停车/预留停车之后。
    DownstreamStorageBoundary,
    /// 下游 claim 区间与既有 claim（含 follower 最小间隙）冲突。
    DownstreamClaimConflict,
}

/// 非 normal 的 bundle 拒绝；调用方必须把 invariant/capacity 映射成零提交 step error。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ConflictAcquireError {
    NoGrant(ConflictResourceNoGrant),
    InvalidBundle,
    Capacity,
    ScratchAllocFailed,
}

/// 冲突仲裁器冷安装失败；与运行期 bundle 拒绝分开，避免丢失宿主可采取的补救语义。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ConflictInstallError {
    InvalidNetwork,
    CapacityOverflow,
    AllocationFailed,
}

/// 单元的成员行保存在每车预约中。计数及句柄异或量允许多车独立释放，
/// 最后只剩一辆时可直接恢复其完整代际句柄，不扫描其他预约。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct ConflictHolders {
    pub(super) count: u32,
    pub(super) slot_xor: u32,
    pub(super) generation_xor: u32,
}

impl ConflictHolders {
    pub(super) fn single(self) -> Option<VehicleHandle> {
        (self.count == 1).then(|| VehicleHandle::new(self.slot_xor, self.generation_xor))
    }

    pub(super) fn held_by_other(self, owner: VehicleHandle) -> bool {
        self.count > 0 && self.single() != Some(owner)
    }

    pub(super) fn insert(&mut self, owner: VehicleHandle) {
        self.count += 1;
        self.slot_xor ^= owner.index();
        self.generation_xor ^= owner.generation();
    }

    pub(super) fn remove(&mut self, owner: VehicleHandle) {
        debug_assert!(self.count > 1 || self.single() == Some(owner));
        self.count -= 1;
        self.slot_xor ^= owner.index();
        self.generation_xor ^= owner.generation();
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ConflictCellAuthority {
    pub(super) zone_committed_owners: ConflictHolders,
    pub(super) reservations: ConflictHolders,
    pub(super) lag: ConflictLagReference,
}

impl Default for ConflictCellAuthority {
    fn default() -> Self {
        Self {
            zone_committed_owners: ConflictHolders::default(),
            reservations: ConflictHolders::default(),
            lag: ConflictLagReference::NoHistory,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(super) struct ConflictCellWorkspace {
    pub(super) frontier: ApproachFrontierCell,
    pub(super) zone_staged_owners: ConflictHolders,
}

/// 已提交 owner 的可重建定位；与 reservation 稀疏行一起移动。
#[derive(Clone, Copy, Default)]
pub(super) struct CommittedOwnerIndex {
    pub(super) committed_cell_count: usize,
    pub(super) committed_downstream_claim_count: usize,
    pub(super) committed_cell_start: usize,
    pub(super) committed_downstream_start: usize,
    pub(super) uncleared_cell_count: usize,
}

/// 只保存本拍 grant 与尚待整理的 crossing，不拥有持久 reservation。
#[derive(Clone, Copy)]
pub(super) struct StagedConflictOwner {
    pub(super) owner: VehicleHandle,
    pub(super) staged_serial: Option<u64>,
    pub(super) staged_cell_count: usize,
    pub(super) staged_downstream_claim_count: usize,
    pub(super) staged_cell_start: usize,
    pub(super) staged_downstream_start: usize,
    pub(super) staged_grant_index: usize,
    pub(super) pending_commit: bool,
}

impl From<ConflictOwnerAuthority> for StagedConflictOwner {
    fn from(value: ConflictOwnerAuthority) -> Self {
        Self {
            owner: value.owner,
            staged_serial: value.staged_serial,
            staged_cell_count: value.staged_cell_count,
            staged_downstream_claim_count: value.staged_downstream_claim_count,
            staged_cell_start: value.staged_cell_start,
            staged_downstream_start: value.staged_downstream_start,
            staged_grant_index: value.staged_grant_index,
            pending_commit: value.pending_commit,
        }
    }
}

impl From<ConflictOwnerAuthority> for CommittedOwnerIndex {
    fn from(value: ConflictOwnerAuthority) -> Self {
        Self {
            committed_cell_count: value.committed_cell_count,
            committed_downstream_claim_count: value.committed_downstream_claim_count,
            committed_cell_start: value.committed_cell_start,
            committed_downstream_start: value.committed_downstream_start,
            uncleared_cell_count: value.uncleared_cell_count,
        }
    }
}

/// crossing 后保留到全部 passage 车尾清空的明确状态。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConflictPassageRange {
    pub(super) route: RouteHandle,
    pub(super) maneuver_occurrence_index: u32,
    pub(super) admission_gate_hop: u32,
    pub(super) first_conflict_occurrence_index: u32,
    pub(super) passage_count: u32,
}

impl ConflictPassageRange {
    /// 构造 passage 范围；`passage_count` 为零或下标溢出时返回 `None`。
    pub(crate) const fn new(
        route: RouteHandle,
        maneuver_occurrence_index: u32,
        admission_gate_hop: u32,
        first_conflict_occurrence_index: u32,
        passage_count: u32,
    ) -> Option<Self> {
        if passage_count == 0
            || first_conflict_occurrence_index
                .checked_add(passage_count)
                .is_none()
        {
            return None;
        }
        Some(Self {
            route,
            maneuver_occurrence_index,
            admission_gate_hop,
            first_conflict_occurrence_index,
            passage_count,
        })
    }

    /// 返回所属的 Route 句柄。
    #[must_use]
    pub const fn route(self) -> RouteHandle {
        self.route
    }
    /// 返回机动出现记录下标。
    #[must_use]
    pub const fn maneuver_occurrence_index(self) -> u32 {
        self.maneuver_occurrence_index
    }
    /// 返回准入 Gate 的 hop 下标。
    #[must_use]
    pub const fn admission_gate_hop(self) -> u32 {
        self.admission_gate_hop
    }
    /// 返回范围内首个冲突出现记录下标。
    #[must_use]
    pub const fn first_conflict_occurrence_index(self) -> u32 {
        self.first_conflict_occurrence_index
    }
    /// 返回范围内的 passage 数量。
    #[must_use]
    pub const fn passage_count(self) -> u32 {
        self.passage_count
    }
}

/// crossing 后保留到全部 passage 车尾清空的明确状态。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConflictReservation {
    pub(super) owner: VehicleHandle,
    pub(super) passage_range: ConflictPassageRange,
    pub(super) downstream_owner: VehicleHandle,
    pub(super) downstream_target: DownstreamRoutePoint,
    pub(super) downstream_claim_count: u32,
    pub(super) acquired_tick: u64,
    pub(super) claim_serial: u64,
}

impl ConflictReservation {
    /// 返回持有该 reservation 的车辆。
    #[must_use]
    pub const fn owner(self) -> VehicleHandle {
        self.owner
    }
    /// 返回 reservation 所属的 Route 句柄。
    #[must_use]
    pub const fn route(self) -> RouteHandle {
        self.passage_range.route()
    }
    /// 返回机动出现记录下标。
    #[must_use]
    pub const fn maneuver_occurrence_index(self) -> u32 {
        self.passage_range.maneuver_occurrence_index()
    }
    /// 返回准入 Gate 的 hop 下标。
    #[must_use]
    pub const fn admission_gate_hop(self) -> u32 {
        self.passage_range.admission_gate_hop()
    }
    /// 返回完整 passage 范围。
    #[must_use]
    pub const fn passage_range(self) -> ConflictPassageRange {
        self.passage_range
    }
    /// 返回 downstream claims 的持有车辆。
    #[must_use]
    pub const fn downstream_owner(self) -> VehicleHandle {
        self.downstream_owner
    }
    /// 返回实际授权的路线终点；重复经过同一物理边时保留精确出现下标。
    #[must_use]
    pub(crate) const fn downstream_target(self) -> DownstreamRoutePoint {
        self.downstream_target
    }
    /// 返回 downstream claim 数量。
    #[must_use]
    pub const fn downstream_claim_count(self) -> u32 {
        self.downstream_claim_count
    }
    /// 返回取得授权时的 tick。
    #[must_use]
    pub const fn acquired_tick(self) -> u64 {
        self.acquired_tick
    }
}

/// 一次成功 `try_acquire` 签发的本拍授权凭证；须由实际 crossing 或等待入场消费。
pub(crate) struct ConflictGrant {
    pub(super) owner: VehicleHandle,
    pub(super) serial: u64,
    pub(super) tick: u64,
    pub(super) waiting_zone: Option<WaitingZoneOrdinal>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct StagedGrant {
    pub(super) owner: VehicleHandle,
    pub(super) serial: u64,
    pub(super) consumed: bool,
    pub(super) shares_coverage: bool,
}

/// 从分离的已提交行、定位索引与暂存行借读出的栈上值。
/// 不持有 heap，也不是第二份可独立提交的 owner 正本。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct ConflictOwnerAuthority {
    pub(super) owner: VehicleHandle,
    pub(super) staged_serial: Option<u64>,
    pub(super) staged_cell_count: usize,
    pub(super) staged_downstream_claim_count: usize,
    pub(super) reservation: Option<ConflictReservation>,
    pub(super) committed_cell_count: usize,
    pub(super) committed_downstream_claim_count: usize,
    pub(super) staged_cell_start: usize,
    pub(super) staged_downstream_start: usize,
    pub(super) staged_grant_index: usize,
    pub(super) committed_cell_start: usize,
    pub(super) committed_downstream_start: usize,
    pub(super) uncleared_cell_count: usize,
    pub(super) pending_commit: bool,
}

impl ConflictOwnerAuthority {
    pub(super) const fn staged(
        owner: VehicleHandle,
        serial: u64,
        cell_count: usize,
        downstream_claim_count: usize,
    ) -> Self {
        Self {
            owner,
            staged_serial: Some(serial),
            staged_cell_count: cell_count,
            staged_downstream_claim_count: downstream_claim_count,
            reservation: None,
            committed_cell_count: 0,
            committed_downstream_claim_count: 0,
            staged_cell_start: 0,
            staged_downstream_start: 0,
            staged_grant_index: 0,
            committed_cell_start: 0,
            committed_downstream_start: 0,
            uncleared_cell_count: 0,
            pending_commit: false,
        }
    }

    pub(super) const fn committed(
        reservation: ConflictReservation,
        cell_count: usize,
        downstream_claim_count: usize,
    ) -> Self {
        Self {
            owner: reservation.owner,
            staged_serial: None,
            staged_cell_count: 0,
            staged_downstream_claim_count: 0,
            reservation: Some(reservation),
            committed_cell_count: cell_count,
            committed_downstream_claim_count: downstream_claim_count,
            staged_cell_start: 0,
            staged_downstream_start: 0,
            staged_grant_index: 0,
            committed_cell_start: 0,
            committed_downstream_start: 0,
            uncleared_cell_count: cell_count,
            pending_commit: true,
        }
    }

    pub(super) const fn consumed(owner: VehicleHandle) -> Self {
        Self {
            owner,
            staged_serial: None,
            staged_cell_count: 0,
            staged_downstream_claim_count: 0,
            reservation: None,
            committed_cell_count: 0,
            committed_downstream_claim_count: 0,
            staged_cell_start: 0,
            staged_downstream_start: 0,
            staged_grant_index: 0,
            committed_cell_start: 0,
            committed_downstream_start: 0,
            uncleared_cell_count: 0,
            pending_commit: false,
        }
    }

    pub(super) const fn has_authority(self) -> bool {
        self.staged_serial.is_some() || self.reservation.is_some()
    }
}

/// crossing 提交结果：新建的 reservation 与可选的等待区准入去向。
pub(crate) struct ConflictCrossingCommit {
    pub(crate) reservation: ConflictReservation,
    /// 供测试断言核对 crossing 同步携带的等待区准入去向。
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) waiting_admission: Option<WaitingZoneOrdinal>,
}

pub(super) struct ConflictCrossingPreflight {
    pub(super) cells: usize,
    pub(super) downstream_claims: usize,
    pub(super) downstream_claim_count: u32,
    pub(super) authority_index: usize,
}

pub(super) struct PureWaitingGrantPreflight {
    pub(super) waiting_zone: WaitingZoneOrdinal,
    pub(super) staged_index: usize,
    pub(super) authority_index: usize,
}

/// cell 在 reservation 生命周期内的阶段：已预约、已占用或已清空。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ConflictPassageStage {
    Reserved,
    Occupied,
    Cleared,
}

impl ConflictPassageStage {
    /// 返回阶段在 journal 中的紧凑编码。
    pub(crate) const fn journal_tag(self) -> u8 {
        match self {
            Self::Reserved => 0,
            Self::Occupied => 1,
            Self::Cleared => 2,
        }
    }

    /// 从 journal 编码还原阶段；未知编码返回 `None`。
    pub(crate) const fn from_journal_tag(tag: u8) -> Option<Self> {
        match tag {
            0 => Some(Self::Reserved),
            1 => Some(Self::Occupied),
            2 => Some(Self::Cleared),
            _ => None,
        }
    }
}

/// 单车对一个通行段的预约。占用阶段随本车的预约释放，清空时刻归共享单元。
#[derive(Clone, Copy, Debug)]
pub(super) struct ReservedPassage {
    pub(super) cell_index: usize,
    pub(super) owner: VehicleHandle,
    pub(super) serial: u64,
    pub(super) stage: ConflictPassageStage,
}

/// 单次 passage 清空的结果：reservation 保留，或随最后净空释放。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ConflictClearOutcome {
    Retained,
    ReservationReleased,
}

/// Waiting reducer 预演后签发的 tick-local 资格；字段私有，宿主无法伪造。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct WaitingAdmissionEntitlement {
    pub(super) owner: VehicleHandle,
    pub(super) zone: WaitingZoneOrdinal,
    pub(super) tick: u64,
}

impl WaitingAdmissionEntitlement {
    /// 构造 tick-local 的等待区准入资格。
    pub(crate) const fn new(owner: VehicleHandle, zone: WaitingZoneOrdinal, tick: u64) -> Self {
        Self { owner, zone, tick }
    }
}

/// 候选所需的完整 Conflict/downstream 资源；声明顺序不承载 winner 语义。
pub(crate) struct GrantResourceBundle<'a> {
    pub(crate) owner: VehicleHandle,
    pub(crate) follower_gap_mm: u32,
    pub(crate) cells: &'a [ConflictPassageAddress],
    pub(crate) downstream: &'a [DownstreamInterval],
    /// 按叠放获准时，序列中还须前进的车辆对候选的腾让义务，由近及远。
    pub(crate) duties: &'a [ClearingDuty],
    pub(crate) waiting_entitlement: Option<WaitingAdmissionEntitlement>,
}

/// Conflict 与 downstream 的唯一 mutation owner。
pub(crate) struct ConflictCommittedState {
    /// 仅在受配时约束的预约上分配，不扩大普通路口每行的复制成本。
    pub(crate) windows: crate::kernel::clearance::ReservationWindows,
    pub(crate) clearance_events: Vec<crate::ClearanceEvent>,
    pub(super) cells: Vec<ConflictCellAuthority>,
    pub(super) committed_cells: Vec<ReservedPassage>,
    pub(super) committed_downstream: Vec<OwnedDownstreamClaim>,
    pub(super) committed_owners: Vec<ConflictReservation>,
    /// 按受益者槽位升序，同一受益者由近及远，因此次序与授予、释放的先后无关。
    pub(super) duties: Vec<ClearingDuty>,
}

impl ConflictCommittedState {
    /// 车辆位置写回以后结束已兑现的义务：每份预约由近及远第一项已到位的，连同更前方的各项。
    ///
    /// 只比较位置，不分配内存，也没有错误出口。
    pub(crate) fn settle_duties(&mut self, mut reached: impl FnMut(&ClearingDuty) -> bool) {
        let mut settled = None;
        self.duties.retain(|duty| {
            if settled != Some(duty.beneficiary) && !reached(duty) {
                return true;
            }
            settled = Some(duty.beneficiary);
            false
        });
    }

    /// 车辆改用另一条路线时，把它的各项义务换算到新路线上的同一次出现。
    pub(crate) fn rebase_duties(
        &mut self,
        vehicle: VehicleHandle,
        old_cursor: u32,
        new_cursor: u32,
    ) {
        for duty in &mut self.duties {
            if duty.vehicle == vehicle {
                duty.required = duty
                    .required
                    .rebase(old_cursor, new_cursor)
                    .expect("validated clearing duty follows its vehicle");
            }
        }
    }

    /// 接在同一受益者已有各项之后。容量在授予时已预留。
    pub(super) fn insert_duty(&mut self, duty: ClearingDuty) {
        let slot = duty.beneficiary.index();
        let at = self
            .duties
            .partition_point(|held| held.beneficiary.index() <= slot);
        self.duties.insert(at, duty);
    }
}

#[cfg(any(test, feature = "execution-evidence"))]
impl ConflictCommittedState {
    /// 测试专用：统计已提交分区保留的逻辑字节数。
    pub(crate) fn retained_logical_bytes(&self) -> u64 {
        let Self {
            windows,
            clearance_events,
            cells,
            committed_cells,
            committed_downstream,
            committed_owners,
            duties,
        } = self;
        windows.retained_logical_bytes()
            + retained_vec_bytes(clearance_events)
            + retained_vec_bytes(cells)
            + retained_vec_bytes(committed_cells)
            + retained_vec_bytes(committed_downstream)
            + retained_vec_bytes(committed_owners)
            + retained_vec_bytes(duties)
    }
}

/// 当前修订内 stream/local 地址到规范 cell 槽位的置换；不拥有静态 passage 语义。
#[derive(Default)]
pub(super) struct ConflictCellLookup {
    pub(super) stream_offsets: Box<[u32]>,
    pub(super) cell_indices: Box<[u32]>,
}

impl ConflictCellLookup {
    pub(super) fn build(
        addresses: &[ConflictPassageAddress],
        stream_count: usize,
    ) -> Result<Self, ConflictInstallError> {
        let offset_count = stream_count
            .checked_add(1)
            .ok_or(ConflictInstallError::CapacityOverflow)?;
        // 受检共享静态路网的每个 stream 至少有一条 passage；不用地址最大键扩张分配。
        if stream_count > addresses.len() {
            return Err(ConflictInstallError::InvalidNetwork);
        }
        if addresses.is_empty() {
            return Ok(Self::default());
        }
        // 共享静态路网的 passage backing 已采用 u32 range，沿用同一可表示范围。
        u32::try_from(addresses.len()).map_err(|_| ConflictInstallError::CapacityOverflow)?;
        let mut offsets = Self::allocate_column(offset_count, 0)?;
        for address in addresses {
            let end_index = address
                .stream
                .index()
                .checked_add(1)
                .ok_or(ConflictInstallError::CapacityOverflow)?;
            let count = offsets
                .get_mut(end_index)
                .ok_or(ConflictInstallError::InvalidNetwork)?;
            *count = count
                .checked_add(1)
                .ok_or(ConflictInstallError::CapacityOverflow)?;
        }
        for stream in 0..stream_count {
            offsets[stream + 1] = offsets[stream + 1]
                .checked_add(offsets[stream])
                .ok_or(ConflictInstallError::CapacityOverflow)?;
        }
        let mut cells = Self::allocate_column(addresses.len(), u32::MAX)?;
        for (cell, address) in addresses.iter().enumerate() {
            let start = offsets[address.stream.index()];
            let end = offsets[address.stream.index() + 1];
            if address.passage_local_index >= end - start {
                return Err(ConflictInstallError::InvalidNetwork);
            }
            let target = &mut cells[(start + address.passage_local_index) as usize];
            if *target != u32::MAX {
                return Err(ConflictInstallError::InvalidNetwork);
            }
            *target = u32::try_from(cell).map_err(|_| ConflictInstallError::CapacityOverflow)?;
        }
        Ok(Self {
            stream_offsets: offsets.into_boxed_slice(),
            cell_indices: cells.into_boxed_slice(),
        })
    }

    pub(super) fn allocate_column(
        len: usize,
        value: u32,
    ) -> Result<Vec<u32>, ConflictInstallError> {
        #[cfg(test)]
        check_allocation_failpoint().map_err(|_| ConflictInstallError::AllocationFailed)?;
        let mut column = Vec::new();
        column
            .try_reserve_exact(len)
            .map_err(|_| ConflictInstallError::AllocationFailed)?;
        column.resize(len, value);
        Ok(column)
    }

    pub(super) fn get(
        &self,
        addresses: &[ConflictPassageAddress],
        address: ConflictPassageAddress,
    ) -> Option<usize> {
        let stream = address.stream.index();
        let start = *self.stream_offsets.get(stream)?;
        let end = *self.stream_offsets.get(stream.checked_add(1)?)?;
        // 必须先限定在本流内，不能让越界 local index 落到下一流的合法槽位。
        if address.passage_local_index >= end - start {
            return None;
        }
        let index = *self
            .cell_indices
            .get((start + address.passage_local_index) as usize)? as usize;
        (addresses.get(index) == Some(&address)).then_some(index)
    }

    #[cfg(any(test, feature = "execution-evidence"))]
    pub(super) fn retained_logical_bytes(&self) -> u64 {
        let Self {
            stream_offsets,
            cell_indices,
        } = self;
        retained_slice_bytes(stream_offsets) + retained_slice_bytes(cell_indices)
    }
}

/// 有序地址上每个 zone 下标的首 cell（zone 无 cell 时为其后首个 cell）。
/// 长度为最大 zone 下标加一；更大的 zone 首 cell 即地址总数。
pub(super) fn build_zone_heads(
    addresses: &[ConflictPassageAddress],
) -> Result<Box<[u32]>, ConflictInstallError> {
    let Some(last) = addresses.last() else {
        return Ok(Box::default());
    };
    let len = last
        .zone
        .index()
        .checked_add(1)
        .ok_or(ConflictInstallError::CapacityOverflow)?;
    let mut heads = Vec::new();
    heads
        .try_reserve_exact(len)
        .map_err(|_| ConflictInstallError::AllocationFailed)?;
    heads.resize(len, 0);
    let mut cell = 0;
    for (zone, head) in heads.iter_mut().enumerate() {
        while addresses
            .get(cell)
            .is_some_and(|address| address.zone.index() < zone)
        {
            cell += 1;
        }
        *head = u32::try_from(cell).map_err(|_| ConflictInstallError::CapacityOverflow)?;
    }
    Ok(heads.into_boxed_slice())
}

/// 由绑定与已提交状态派生的 cell/owner/downstream 索引；downstream 按脏标记懒重建。
pub(crate) struct ConflictDerivedIndexes {
    pub(super) addresses: Box<[ConflictPassageAddress]>,
    pub(super) cell_lookup: ConflictCellLookup,
    /// 按 zone 下标的首 cell 下标，等于在有序地址上按 zone 二分的结果。
    pub(super) zone_heads: Box<[u32]>,
    pub(super) owner_indexes: Vec<CommittedOwnerIndex>,
    pub(super) owner_lookup: Vec<Option<std::num::NonZeroU32>>,
    pub(super) downstream_index: crate::kernel::downstream_index::DownstreamIndex,
    pub(super) downstream_index_dirty: bool,
    pub(super) conflict_capacity: usize,
    pub(super) vehicle_capacity: usize,
}

impl ConflictDerivedIndexes {
    /// 在首批只读消费者之前同步已提交下游预约的派生索引。
    pub(crate) fn ensure_downstream_index(
        &mut self,
        committed: &ConflictCommittedState,
    ) -> Result<(), ConflictAcquireError> {
        if !self.downstream_index_dirty {
            return Ok(());
        }
        self.downstream_index.clear();
        self.downstream_index
            .reserve(committed.committed_downstream.len())?;
        for claim in &committed.committed_downstream {
            self.downstream_index
                .insert(claim.interval, claim.owner, claim.follower_gap_mm);
        }
        self.downstream_index_dirty = false;
        Ok(())
    }
}

#[cfg(any(test, feature = "execution-evidence"))]
impl ConflictDerivedIndexes {
    /// 测试专用：统计派生索引保留的逻辑字节数。
    pub(crate) fn retained_logical_bytes(&self) -> u64 {
        let Self {
            addresses,
            cell_lookup,
            zone_heads,
            owner_indexes,
            owner_lookup,
            downstream_index,
            downstream_index_dirty: _,
            conflict_capacity: _,
            vehicle_capacity: _,
        } = self;
        retained_slice_bytes(addresses)
            + cell_lookup.retained_logical_bytes()
            + retained_slice_bytes(zone_heads)
            + retained_vec_bytes(owner_indexes)
            + retained_vec_bytes(owner_lookup)
            + downstream_index.retained_logical_bytes()
    }
}

/// 单写者事务的暂存工作区：本拍 staged 资源、grant 与 scratch 缓冲。
pub(crate) struct ConflictWorkspace {
    pub(crate) clearance_events: Vec<crate::ClearanceEvent>,
    pub(super) cell_workspace: Vec<ConflictCellWorkspace>,
    /// 本拍写过接近 frontier 的 cell 下标；下一拍只清这些 cell。记录扩容失败时
    /// 置 `frontier_dirty_overflow`，下一拍退回全表清空。
    pub(super) frontier_dirty: Vec<u32>,
    pub(super) frontier_dirty_overflow: bool,
    pub(super) staged_cells: Vec<(usize, VehicleHandle, u64)>,
    pub(super) scratch_cell_indices: Vec<usize>,
    pub(super) staged_downstream: Vec<OwnedDownstreamClaim>,
    /// 本拍授予产生的腾让义务，同一受益者连续、由近及远。
    pub(super) staged_duties: Vec<ClearingDuty>,
    pub(super) staged_grants: Vec<StagedGrant>,
    pub(super) staged_owners: Vec<StagedConflictOwner>,
    pub(super) staged_owner_count: usize,
    pub(super) staged_owner_lookup: Vec<Option<std::num::NonZeroU32>>,
    pub(super) staged_downstream_index: crate::kernel::downstream_index::DownstreamIndex,
    pub(super) next_serial: u64,
}

/// 完整 step 准备前的私有授权序号；失败时须先销毁全部本次 grant 才可恢复。
pub(crate) struct ConflictSerialCheckpoint(u64);

impl ConflictWorkspace {
    /// 已删除部分暂存行；保留者数量不超过原节点容量。
    pub(super) fn reindex_retained_downstream(&mut self) {
        self.staged_downstream_index.clear();
        for claim in &self.staged_downstream {
            self.staged_downstream_index
                .insert(claim.interval, claim.owner, claim.follower_gap_mm);
        }
    }

    pub(crate) fn serial_checkpoint(&self) -> ConflictSerialCheckpoint {
        ConflictSerialCheckpoint(self.next_serial)
    }

    /// 只用于完整 step 的失败收尾，不改变正常提交后 discard 的序号语义。
    pub(crate) fn restore_serial(&mut self, checkpoint: ConflictSerialCheckpoint) {
        debug_assert!(self.staged_grants.is_empty());
        debug_assert!(self.staged_owners.is_empty());
        debug_assert!(self.staged_cells.is_empty());
        debug_assert!(self.staged_downstream.is_empty());
        debug_assert!(self.staged_duties.is_empty());
        self.next_serial = checkpoint.0;
    }
}

#[cfg(test)]
impl ConflictWorkspace {
    pub(crate) fn set_serial_for_test(&mut self, serial: u64) {
        self.next_serial = serial;
    }

    pub(crate) fn serial_for_test(&self) -> u64 {
        self.next_serial
    }
}

#[cfg(any(test, feature = "execution-evidence"))]
impl ConflictWorkspace {
    /// 测试与执行证据专用：统计暂存工作区保留的逻辑字节数。
    pub(crate) fn retained_logical_bytes(&self) -> u64 {
        let Self {
            clearance_events,
            cell_workspace,
            frontier_dirty,
            frontier_dirty_overflow: _,
            staged_cells,
            scratch_cell_indices,
            staged_downstream,
            staged_duties,
            staged_grants,
            staged_owners,
            staged_owner_count: _,
            staged_owner_lookup,
            staged_downstream_index,
            next_serial: _,
        } = self;
        retained_vec_bytes(cell_workspace)
            + retained_vec_bytes(clearance_events)
            + retained_vec_bytes(frontier_dirty)
            + retained_vec_bytes(staged_cells)
            + retained_vec_bytes(scratch_cell_indices)
            + retained_vec_bytes(staged_downstream)
            + retained_vec_bytes(staged_duties)
            + retained_vec_bytes(staged_grants)
            + retained_vec_bytes(staged_owners)
            + retained_vec_bytes(staged_owner_lookup)
            + staged_downstream_index.retained_logical_bytes()
    }
}
