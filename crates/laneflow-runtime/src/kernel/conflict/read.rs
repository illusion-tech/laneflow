use super::downstream::{DownstreamInterval, DownstreamRoutePoint};
use super::model::{
    ConflictGapOutcome, ConflictLagReference, ConflictPassageAddress, ConflictYieldOutcome,
    check_gap,
};
use super::state::{
    ClearingDuty, CommittedConflictIndexEntry, ConflictAcquireError, ConflictCellWorkspace,
    ConflictCommittedState, ConflictCrossingPreflight, ConflictDerivedIndexes, ConflictGrant,
    ConflictOwnerAuthority, ConflictPassageRange, ConflictPassageStage, ConflictPersistenceView,
    ConflictReservation, ConflictWorkspace, OwnedDownstreamClaim, PureWaitingGrantPreflight,
    StagedConflictOwner, StagedGrant, duties_of,
};
#[cfg(test)]
use super::*;
use super::{ConflictRead, intervals_conflict};
use crate::VehicleHandle;
use laneflow_static_contract::{ConflictZoneOrdinal, ParticipantStreamOrdinal};

impl<'a> ConflictRead<'a> {
    /// 构造带暂存覆盖层的只读视图。
    pub(crate) fn new(
        committed: &'a ConflictCommittedState,
        derived: &'a ConflictDerivedIndexes,
        workspace: &'a ConflictWorkspace,
    ) -> Self {
        Self {
            committed,
            derived,
            workspace: Some(workspace),
        }
    }
    /// 已提交下游声明有多少条。
    pub(crate) fn committed_downstream_len(self) -> usize {
        self.committed.committed_downstream.len()
    }

    /// 已提交下游声明的车主、区间和该声明要求的后车间隙。
    pub(crate) fn for_each_committed_downstream(
        self,
        mut visit: impl FnMut(VehicleHandle, DownstreamInterval, u32),
    ) {
        for claim in &self.committed.committed_downstream {
            visit(claim.owner, claim.interval, claim.follower_gap_mm);
        }
    }

    /// 已提交的下游声明是否挡住这段车身。索引未就绪时读取物理账本。
    pub(crate) fn committed_downstream_conflicts(
        self,
        interval: DownstreamInterval,
        owner: VehicleHandle,
        gap_mm: u32,
    ) -> bool {
        self.committed_downstream_conflicts_except(interval, gap_mm, |held| held == owner)
    }

    pub(super) fn committed_downstream_conflicts_except(
        self,
        interval: DownstreamInterval,
        gap_mm: u32,
        exempt: impl Fn(VehicleHandle) -> bool,
    ) -> bool {
        if self.committed.committed_downstream.is_empty() {
            return false;
        }
        if !self.derived.downstream_index_dirty {
            return self
                .derived
                .downstream_index
                .conflicts_except(interval, gap_mm, exempt);
        }
        self.committed.committed_downstream.iter().any(|claim| {
            #[cfg(test)]
            count_conflict_work(|work| work.downstream_interval_visits += 1);
            !exempt(claim.owner)
                && intervals_conflict(interval, gap_mm, claim.interval, claim.follower_gap_mm)
        })
    }

    /// 已提交的下游声明与 `interval` 重叠的预约，给出它在 [`Self::committed_reservations`] 中的下标。
    ///
    /// 同一份预约可以给出多次。索引未就绪时读取物理账本。
    pub(crate) fn visit_committed_claimants(
        self,
        interval: DownstreamInterval,
        mut visit: impl FnMut(usize),
    ) {
        let mut offer = |owner| {
            if let Some(index) = self.committed_reservation_index(owner) {
                visit(index);
            }
        };
        if !self.derived.downstream_index_dirty {
            self.derived
                .downstream_index
                .visit_owners(interval, &mut offer);
            return;
        }
        for claim in &self.committed.committed_downstream {
            if intervals_conflict(interval, 0, claim.interval, 0) {
                offer(claim.owner);
            }
        }
    }

    /// `owner` 的预约在 [`Self::committed_reservations`] 中的下标。
    pub(crate) fn committed_reservation_index(self, owner: VehicleHandle) -> Option<usize> {
        self.committed_owner_index(owner.index() as usize)
            .filter(|index| {
                self.committed
                    .committed_owners
                    .get(*index)
                    .is_some_and(|reservation| reservation.owner == owner)
            })
    }

    /// 横移申请与同拍已授予的普通路口下游声明共用物理边与方向性间距。
    pub(crate) fn handoff_downstream_conflicts(
        self,
        interval: DownstreamInterval,
        owner: VehicleHandle,
        gap_mm: u32,
    ) -> bool {
        self.downstream_conflicts_except(interval, gap_mm, |held| held == owner)
    }

    pub(in crate::kernel) fn downstream_conflicts_except(
        self,
        interval: DownstreamInterval,
        gap_mm: u32,
        exempt: impl Fn(VehicleHandle) -> bool,
    ) -> bool {
        self.committed_downstream_conflicts_except(interval, gap_mm, &exempt)
            || self.workspace.is_some_and(|workspace| {
                workspace
                    .staged_downstream_index
                    .conflicts_except(interval, gap_mm, exempt)
            })
    }

    pub(crate) fn cell_len(self) -> usize {
        self.derived.addresses.len()
    }

    pub(crate) fn cell_index_of(self, address: ConflictPassageAddress) -> Option<usize> {
        self.cell_index(address).ok()
    }

    /// 格点下标对应的地址。
    #[cfg(feature = "placement-fixtures")]
    pub(crate) fn cell_address(self, index: usize) -> Option<ConflictPassageAddress> {
        self.derived.addresses.get(index).copied()
    }

    /// 构造仅覆盖已提交状态的只读视图。
    pub(crate) fn committed(
        committed: &'a ConflictCommittedState,
        derived: &'a ConflictDerivedIndexes,
    ) -> Self {
        Self {
            committed,
            derived,
            workspace: None,
        }
    }

    /// 读取指定 cell 的滞后基准；未知地址返回 `None`。
    pub(crate) fn lag_reference(
        self,
        address: ConflictPassageAddress,
    ) -> Option<ConflictLagReference> {
        let index = self.cell_index(address).ok()?;
        Some(
            self.committed
                .cells
                .get(index)
                .map_or(ConflictLagReference::NoHistory, |cell| cell.lag),
        )
    }

    /// 按当前修订的规范 address 序返回非 `NoHistory` 行。调用方在
    /// 持久化前将 address 解析为稳定 locator 并按 locator 字节重排。
    pub(crate) fn persisted_lag_rows(
        self,
    ) -> impl Iterator<Item = (ConflictPassageAddress, ConflictLagReference)> + 'a {
        self.derived
            .addresses
            .iter()
            .copied()
            .enumerate()
            .filter_map(|(index, address)| {
                let reference = self
                    .committed
                    .cells
                    .get(index)
                    .map_or(ConflictLagReference::NoHistory, |cell| cell.lag);
                (reference != ConflictLagReference::NoHistory).then_some((address, reference))
            })
    }

    /// 按规范 address 序返回迁移所需的 cell 正本。reservation 标记直接来自
    /// arbiter 唯一事实来源，调用方不再为每个 cell 扫描车辆表。
    pub(crate) fn migration_rows(
        self,
    ) -> impl Iterator<Item = (ConflictPassageAddress, ConflictLagReference, bool)> + 'a {
        self.derived
            .addresses
            .iter()
            .copied()
            .enumerate()
            .map(move |(index, address)| {
                let cell = self.committed.cells.get(index).copied().unwrap_or_default();
                (address, cell.lag, cell.reservations.count != 0)
            })
    }

    /// 以一次线性扫描建立 snapshot/cutover 使用的 committed authority 视图。
    ///
    /// `committed_downstream` 的同一 reservation claims 在 commit 时连续追加，
    /// release 只稳定 retain，因此这里同时验证连续性、计数和 serial 归属。
    pub(crate) fn persistence_view(
        self,
        index: &'a mut [Option<CommittedConflictIndexEntry>],
    ) -> Option<ConflictPersistenceView<'a>> {
        if index.len() != self.derived.vehicle_capacity {
            return None;
        }
        index.fill(None);
        let mut downstream_start = 0_usize;
        let mut owners = 0;
        while let Some(first_claim) = self.committed.committed_downstream.get(downstream_start) {
            let reservation = self.owner_authority(first_claim.owner)?.reservation?;
            owners += 1;
            let owner_index = reservation.owner.index() as usize;
            let downstream_count = usize::try_from(reservation.downstream_claim_count).ok()?;
            let downstream_end = downstream_start.checked_add(downstream_count)?;
            let claims = self
                .committed
                .committed_downstream
                .get(downstream_start..downstream_end)?;
            if claims.iter().any(|claim| {
                claim.owner != reservation.owner || claim.serial != reservation.claim_serial
            }) {
                return None;
            }
            let slot = index.get_mut(owner_index)?;
            if slot.is_some() {
                return None;
            }
            *slot = Some(CommittedConflictIndexEntry {
                reservation,
                downstream_start,
                downstream_count,
            });
            downstream_start = downstream_end;
        }
        if downstream_start != self.committed.committed_downstream.len()
            || owners
                != self
                    .owners()
                    .filter(|owner| owner.reservation.is_some())
                    .count()
        {
            return None;
        }
        Some(ConflictPersistenceView {
            downstream: &self.committed.committed_downstream,
            duties: &self.committed.duties,
            index,
        })
    }

    /// 返回规范地址表中的 cell 总数。
    pub(crate) fn cell_count(self) -> usize {
        self.derived.addresses.len()
    }

    /// 按规范顺序迭代全部 passage 地址。
    pub(crate) fn addresses(self) -> impl Iterator<Item = ConflictPassageAddress> + 'a {
        self.derived.addresses.iter().copied()
    }

    /// 判断地址是否存在于规范地址表。
    pub(crate) fn contains_address(self, address: ConflictPassageAddress) -> bool {
        self.cell_index(address).is_ok()
    }

    /// 在已排序的规范地址表中解析唯一 `(zone, stream)` locator。
    ///
    /// 同一 stream 对同一 zone 存在多个 passage 时保持失败关闭；无需为 restore/
    /// cutover 另建常驻或临时索引。
    pub(crate) fn unique_address(
        self,
        zone: ConflictZoneOrdinal,
        stream: ParticipantStreamOrdinal,
    ) -> Option<ConflictPassageAddress> {
        let key = (zone, stream);
        let start = self
            .derived
            .addresses
            .partition_point(|address| (address.zone(), address.stream) < key);
        let address = *self.derived.addresses.get(start)?;
        if (address.zone(), address.stream) != key
            || self
                .derived
                .addresses
                .get(start + 1)
                .is_some_and(|next| (next.zone(), next.stream) == key)
        {
            return None;
        }
        Some(address)
    }

    /// 测试专用：仲裁器是否完全无任何资源裁决权、暂存与历史。
    #[cfg(test)]
    pub(crate) fn is_empty(self) -> bool {
        self.cell_workspace()
            .iter()
            .all(|cell| cell.zone_staged_owners.count == 0)
            && self.staged_cells().is_empty()
            && self.committed.committed_cells.is_empty()
            && self.staged_downstream().is_empty()
            && self.committed.committed_downstream.is_empty()
            && self.staged_duties().is_empty()
            && self.committed.duties.is_empty()
            && self.staged_grants().is_empty()
            && self.owner_count() == 0
            && self.committed.cells.iter().all(|cell| {
                cell.reservations.count == 0
                    && cell.zone_committed_owners.count == 0
                    && cell.lag == ConflictLagReference::NoHistory
            })
    }

    /// 指定 owner 是否持有任何 staged 或 committed 正本。
    pub(crate) fn has_authority(self, owner: VehicleHandle) -> bool {
        self.owner_authority(owner)
            .is_some_and(|authority| authority.has_authority())
    }

    /// 判断指定 cell 的 reservation 是否归属该 owner。
    pub(crate) fn reservation_has_cell(
        self,
        owner: VehicleHandle,
        address: ConflictPassageAddress,
    ) -> bool {
        self.cell_index(address).ok().is_some_and(|index| {
            self.committed.cells.get(index).is_some_and(|cell| {
                cell.reservations.single() == Some(owner)
                    || (cell.reservations.count > 1
                        && self.passage_row_index(owner, index).is_some())
            })
        })
    }

    /// 查询 owner 在指定 cell 上的阶段；无 reservation 时返回 `None`。
    pub(crate) fn passage_stage(
        self,
        owner: VehicleHandle,
        address: ConflictPassageAddress,
    ) -> Option<ConflictPassageStage> {
        let index = self.passage_row_index(owner, self.cell_index(address).ok()?)?;
        Some(self.committed.committed_cells[index].stage)
    }

    pub(super) fn passage_row_index(
        self,
        owner: VehicleHandle,
        cell_index: usize,
    ) -> Option<usize> {
        let owner_index = self.committed_owner_index(owner.index() as usize)?;
        if self.committed.committed_owners.get(owner_index)?.owner != owner {
            return None;
        }
        let location = self.derived.owner_indexes.get(owner_index)?;
        let start = location.committed_cell_start;
        let end = start.checked_add(location.committed_cell_count)?;
        let rows = self.committed.committed_cells.get(start..end)?;
        let offset = rows
            .binary_search_by_key(&cell_index, |row| row.cell_index)
            .ok()?;
        (rows[offset].owner == owner).then_some(start + offset)
    }

    /// 返回 owner 的已提交 reservation。
    pub(crate) fn reservation(self, owner: VehicleHandle) -> Option<ConflictReservation> {
        self.owner_authority(owner)?.reservation
    }

    pub(crate) fn committed_reservations(self) -> &'a [ConflictReservation] {
        &self.committed.committed_owners
    }

    /// 已提交、尚未兑现的全部腾让义务；同一受益者连续、由近及远。
    pub(crate) fn duties(self) -> &'a [ClearingDuty] {
        &self.committed.duties
    }

    /// 以 `beneficiary` 的预约为受益者的各项，由近及远。
    pub(crate) fn duties_to(self, beneficiary: VehicleHandle) -> &'a [ClearingDuty] {
        duties_of(&self.committed.duties, beneficiary)
    }

    /// 本拍授予产生、还没有随过门提交的腾让义务。
    pub(crate) fn staged_duties(self) -> &'a [ClearingDuty] {
        self.workspace
            .map_or(&[], |workspace| workspace.staged_duties.as_slice())
    }

    pub(crate) fn reservation_shares_cell(self, owner: VehicleHandle) -> bool {
        self.owner_authority(owner).is_some_and(|authority| {
            self.committed
                .committed_cells
                .get(authority.committed_cell_start)
                .and_then(|row| self.committed.cells.get(row.cell_index))
                .is_some_and(|cell| cell.reservations.count > 1)
        })
    }

    /// 校验处于 Clearing 相位的车辆状态与 reservation 正本逐项一致。
    pub(crate) fn state_valid(self, state: &crate::VehicleState) -> bool {
        let Some(traversal) = state.maneuver_traversal else {
            return !self.has_authority(state.handle);
        };
        let crate::ManeuverTraversalPhase::Clearing { admission_gate_hop } = traversal.phase else {
            return !self.has_authority(state.handle);
        };
        let Some(authority) = self.owner_authority(state.handle) else {
            return false;
        };
        let Some(reservation) = authority.reservation else {
            return false;
        };
        if state.status != crate::VehicleStatus::Active
            || state.waiting_membership.is_some()
            || traversal.route != state.route
            || traversal.maneuver_occurrence_index != reservation.maneuver_occurrence_index()
            || admission_gate_hop != reservation.admission_gate_hop()
            || reservation.owner != state.handle
            || reservation.route() != state.route
            || reservation.downstream_owner != state.handle
            || authority.staged_serial.is_some()
            || authority.staged_cell_count != 0
            || authority.staged_downstream_claim_count != 0
        {
            return false;
        }
        authority.committed_cell_count != 0
            && u32::try_from(authority.committed_cell_count).ok()
                == Some(reservation.passage_range.passage_count)
            && u32::try_from(authority.committed_downstream_claim_count).ok()
                == Some(reservation.downstream_claim_count)
    }

    /// 校验全部 owner 正本的计数、serial、范围与 cell 归属不变量。
    pub(crate) fn authority_owners_valid(
        self,
        mut owner_valid: impl FnMut(VehicleHandle) -> bool,
        fixed_delta_time_ms: u64,
    ) -> bool {
        self.authority_rows_valid(&mut owner_valid, fixed_delta_time_ms)
            && self.authority_cells_valid(0..self.committed.cells.len(), &mut owner_valid)
                == Some(self.committed.committed_cells.len())
    }

    /// owner 行、staged/committed 行与 grant 的裁决不变量；不扫 cell 表。
    pub(crate) fn authority_head_valid(
        self,
        mut owner_valid: impl FnMut(VehicleHandle) -> bool,
    ) -> bool {
        let mut staged_cell_count = 0_usize;
        let mut committed_cell_count = 0_usize;
        let mut staged_downstream_claim_count = 0_usize;
        let mut committed_downstream_claim_count = 0_usize;
        let mut staged_owner_count = 0_usize;
        for authority in self.owners() {
            staged_cell_count += authority.staged_cell_count;
            committed_cell_count += authority.committed_cell_count;
            staged_downstream_claim_count += authority.staged_downstream_claim_count;
            committed_downstream_claim_count += authority.committed_downstream_claim_count;
            staged_owner_count += usize::from(authority.staged_serial.is_some());
        }
        if staged_cell_count != self.staged_cells().len()
            || committed_cell_count != self.committed.committed_cells.len()
            || staged_downstream_claim_count != self.staged_downstream().len()
            || committed_downstream_claim_count != self.committed.committed_downstream.len()
            || staged_owner_count
                != self
                    .staged_grants()
                    .iter()
                    .filter(|grant| !grant.consumed)
                    .count()
        {
            return false;
        }
        self.staged_owners_only()
            .all(|authority| self.owner_row_valid(authority, &mut owner_valid))
            && self.staged_cells().iter().all(|(_, owner, serial)| {
                self.owner_authority(*owner)
                    .is_some_and(|authority| authority.staged_serial == Some(*serial))
            })
            && self.staged_downstream().iter().all(|claim| {
                self.owner_authority(claim.owner)
                    .is_some_and(|authority| authority.staged_serial == Some(claim.serial))
            })
            && self.committed.committed_downstream.iter().all(|claim| {
                self.owner_authority(claim.owner).is_some_and(|authority| {
                    authority
                        .reservation
                        .is_some_and(|reservation| reservation.claim_serial == claim.serial)
                })
            })
            && self.staged_grants().iter().all(|grant| {
                grant.consumed
                    || self
                        .owner_authority(grant.owner)
                        .is_some_and(|authority| authority.staged_serial == Some(grant.serial))
            })
    }

    /// owner 行、staged/committed 行与 grant 的裁决不变量；不扫 cell 表。
    pub(crate) fn authority_rows_valid(
        self,
        mut owner_valid: impl FnMut(VehicleHandle) -> bool,
        fixed_delta_time_ms: u64,
    ) -> bool {
        let (_, owners, committed_cells) = self.authority_row_counts();
        self.authority_head_valid(&mut owner_valid)
            && self.authority_owner_rows_valid(0..owners, &mut owner_valid)
            && self.authority_committed_cell_rows_valid(0..committed_cells, fixed_delta_time_ms)
    }

    /// cell 表、committed owner 与 committed cell 行数；并行预检按这些长度切段。
    pub(crate) fn authority_row_counts(self) -> (usize, usize, usize) {
        (
            self.committed.cells.len(),
            self.committed.committed_owners.len(),
            self.committed.committed_cells.len(),
        )
    }

    /// 一段 committed owner 的行不变量。
    pub(crate) fn authority_owner_rows_valid(
        self,
        range: core::ops::Range<usize>,
        mut owner_valid: impl FnMut(VehicleHandle) -> bool,
    ) -> bool {
        self.committed
            .committed_owners
            .get(range)
            .is_some_and(|owners| {
                owners.iter().all(|owner| {
                    let authority = self
                        .owner_at(owner.owner.index() as usize)
                        .expect("committed owner");
                    self.owner_row_valid(authority, &mut owner_valid)
                })
            })
    }

    /// 一段 committed cell 行与其 owner、cell 状态的一致性。
    pub(crate) fn authority_committed_cell_rows_valid(
        self,
        range: core::ops::Range<usize>,
        fixed_delta_time_ms: u64,
    ) -> bool {
        let Some(rows) = self.committed.committed_cells.get(range) else {
            return false;
        };
        rows.iter().all(|row| {
            let Some(reservation) = self.reservation(row.owner) else {
                return false;
            };
            let Some(acquired_ms) = reservation.acquired_tick.checked_mul(fixed_delta_time_ms) else {
                return false;
            };
            let Some(cell) = self.committed.cells.get(row.cell_index) else {
                return false;
            };
            reservation.claim_serial == row.serial
                && (cell.reservations.single() == Some(row.owner) || cell.reservations.count > 1)
                && (row.stage != ConflictPassageStage::Cleared
                    || matches!(cell.lag, ConflictLagReference::ActualClear(time) if time >= acquired_ms))
        })
    }

    pub(super) fn owner_row_valid(
        self,
        authority: ConflictOwnerAuthority,
        mut owner_valid: impl FnMut(VehicleHandle) -> bool,
    ) -> bool {
        owner_valid(authority.owner)
            && self.owner_authority_index(authority.owner) == Ok(authority.owner.index() as usize)
            && !authority.pending_commit
            && self.owner_ranges_valid(authority)
            && (!(authority.staged_serial.is_some() && authority.reservation.is_some()))
            && (authority.has_authority()
                || (authority.staged_cell_count == 0
                    && authority.staged_downstream_claim_count == 0
                    && authority.committed_cell_count == 0
                    && authority.committed_downstream_claim_count == 0))
            && authority.reservation.is_none_or(|reservation| {
                reservation.owner == authority.owner
                    && reservation.downstream_owner == authority.owner
                    && authority.committed_cell_count != 0
                    && authority.committed_downstream_claim_count != 0
            })
    }

    /// 只在 staged 分区、尚无 committed reservation 的 owner。
    pub(super) fn staged_owners_only(self) -> impl Iterator<Item = ConflictOwnerAuthority> + 'a {
        self.staged_owners()
            .iter()
            .filter(move |owner| {
                self.committed_owner_index(owner.owner.index() as usize)
                    .is_none()
            })
            .map(move |owner| {
                self.owner_at(owner.owner.index() as usize)
                    .expect("staged owner")
            })
    }

    /// 一段 cell 的裁决不变量；全部成立时返回段内持有 reservation 的 cell 数，
    /// 各段之和须等于 committed cell 行数。
    pub(crate) fn authority_cells_valid(
        self,
        range: core::ops::Range<usize>,
        mut owner_valid: impl FnMut(VehicleHandle) -> bool,
    ) -> Option<usize> {
        let mut reserved = 0_usize;
        for cell in self.committed.cells.get(range)? {
            if !cell.reservations.single().is_none_or(&mut owner_valid) {
                return None;
            }
            reserved = reserved.checked_add(cell.reservations.count as usize)?;
        }
        Some(reserved)
    }

    /// 车主已提交的下游声明，按物理边排序。
    pub(super) fn committed_claims(
        self,
        owner: VehicleHandle,
    ) -> Option<&'a [OwnedDownstreamClaim]> {
        let authority = self.owner_authority(owner)?;
        let start = authority.committed_downstream_start;
        self.committed
            .committed_downstream
            .get(start..start.checked_add(authority.committed_downstream_claim_count)?)
    }

    pub(super) fn owner_ranges_valid(self, authority: ConflictOwnerAuthority) -> bool {
        let cells = self.committed.committed_cells.get(
            authority.committed_cell_start
                ..authority.committed_cell_start + authority.committed_cell_count,
        );
        let claims = self.committed.committed_downstream.get(
            authority.committed_downstream_start
                ..authority.committed_downstream_start + authority.committed_downstream_claim_count,
        );
        if authority.reservation.is_some() {
            let Some(cells) = cells else {
                return false;
            };
            let Some(claims) = claims else {
                return false;
            };
            if cells.iter().any(|row| row.owner != authority.owner)
                || cells
                    .windows(2)
                    .any(|pair| pair[0].cell_index >= pair[1].cell_index)
                || claims.iter().any(|row| row.owner != authority.owner)
                || cells
                    .iter()
                    .filter(|row| row.stage != ConflictPassageStage::Cleared)
                    .count()
                    != authority.uncleared_cell_count
                || authority.uncleared_cell_count == 0
            {
                return false;
            }
            if cells.iter().any(|row| {
                let holders =
                    self.committed.cells[self.zone_head(row.cell_index)].zone_committed_owners;
                holders.count == 0
                    || (holders.count == 1 && holders.single() != Some(authority.owner))
            }) {
                return false;
            }
        }
        if authority.staged_serial.is_some() {
            let cells = self.staged_cells().get(
                authority.staged_cell_start
                    ..authority.staged_cell_start + authority.staged_cell_count,
            );
            let claims = self.staged_downstream().get(
                authority.staged_downstream_start
                    ..authority.staged_downstream_start + authority.staged_downstream_claim_count,
            );
            if cells.is_none_or(|cells| cells.iter().any(|row| row.1 != authority.owner))
                || claims.is_none_or(|claims| claims.iter().any(|row| row.owner != authority.owner))
                || self
                    .staged_grants()
                    .get(authority.staged_grant_index)
                    .is_none_or(|grant| grant.owner != authority.owner || grant.consumed)
            {
                return false;
            }
        }
        true
    }

    /// 对 exact yield-target cell 求值占用与滞后/领先间隙结果。
    pub(crate) fn evaluate_yield_target(
        self,
        subject: VehicleHandle,
        target: ConflictPassageAddress,
        now_ms: u64,
        required_lag_ms: u64,
        required_lead_ms: u64,
    ) -> Option<ConflictYieldOutcome> {
        #[cfg(test)]
        count_conflict_work(|counts| counts.yield_queries += 1);
        let index = self.cell_index(target).ok()?;
        let cell = self.committed.cells.get(index).copied().unwrap_or_default();
        if self.zone_owned_by_other(target.zone(), subject) {
            return Some(ConflictYieldOutcome::Occupied);
        }
        self.yield_gaps(
            index,
            subject,
            now_ms,
            cell.lag,
            required_lag_ms,
            required_lead_ms,
        )
    }

    /// 已证明覆盖资源仅由同一跟入链持有；只免除滞后间隙，领先间隙保持原判据。
    pub(crate) fn platoon_yield_target(
        self,
        subject: VehicleHandle,
        target: ConflictPassageAddress,
        now_ms: u64,
        required_lead_ms: u64,
    ) -> Option<ConflictYieldOutcome> {
        self.yield_gaps(
            self.cell_index(target).ok()?,
            subject,
            now_ms,
            ConflictLagReference::NoHistory,
            0,
            required_lead_ms,
        )
    }

    pub(super) fn yield_gaps(
        self,
        index: usize,
        subject: VehicleHandle,
        now_ms: u64,
        lag: ConflictLagReference,
        required_lag_ms: u64,
        required_lead_ms: u64,
    ) -> Option<ConflictYieldOutcome> {
        Some(
            match check_gap(
                now_ms,
                lag,
                required_lag_ms,
                self.cell_workspace()
                    .get(index)
                    .copied()
                    .unwrap_or_default()
                    .frontier
                    .value_excluding(subject),
                required_lead_ms,
            )? {
                ConflictGapOutcome::Accepted => ConflictYieldOutcome::Accepted,
                ConflictGapOutcome::LagGap => ConflictYieldOutcome::LagGap,
                ConflictGapOutcome::LeadGap => ConflictYieldOutcome::LeadGap,
                ConflictGapOutcome::ApproachUnprovable => ConflictYieldOutcome::ApproachUnprovable,
            },
        )
    }

    /// 校验 grant 与 passage 范围能否提交 crossing，不产生任何变更。
    pub(crate) fn validate_gate_crossing(
        self,
        grant: &ConflictGrant,
        passage_range: ConflictPassageRange,
        downstream_target: DownstreamRoutePoint,
    ) -> Result<(), ConflictAcquireError> {
        self.crossing_commit_preflight(grant, passage_range, downstream_target, None)
            .map(|_| ())
    }

    pub(super) fn crossing_commit_preflight(
        self,
        grant: &ConflictGrant,
        passage_range: ConflictPassageRange,
        downstream_target: DownstreamRoutePoint,
        entered_passage: Option<ConflictPassageAddress>,
    ) -> Result<ConflictCrossingPreflight, ConflictAcquireError> {
        let authority_index = self
            .owner_authority_index(grant.owner)
            .map_err(|_| ConflictAcquireError::InvalidBundle)?;
        let authority = self.owner_at(authority_index).expect("owner authority");
        let cells = authority.staged_cell_count;
        let downstream_claims = authority.staged_downstream_claim_count;
        let cell_count = u32::try_from(cells).map_err(|_| ConflictAcquireError::Capacity)?;
        let downstream_claim_count =
            u32::try_from(downstream_claims).map_err(|_| ConflictAcquireError::Capacity)?;
        let staged = self
            .staged_grants()
            .get(authority.staged_grant_index)
            .ok_or(ConflictAcquireError::InvalidBundle)?;
        let cell_rows = self
            .staged_cells()
            .get(authority.staged_cell_start..authority.staged_cell_start + cells)
            .ok_or(ConflictAcquireError::InvalidBundle)?;
        let claim_rows = self
            .staged_downstream()
            .get(
                authority.staged_downstream_start
                    ..authority.staged_downstream_start + downstream_claims,
            )
            .ok_or(ConflictAcquireError::InvalidBundle)?;
        let entered_index = entered_passage
            .map(|address| self.cell_index(address))
            .transpose()?;
        if downstream_target.carry_um() != 0
            || downstream_target.route_edge_index() < passage_range.admission_gate_hop()
            || cells == 0
            || downstream_claims == 0
            || passage_range.passage_count != cell_count
            || staged.owner != grant.owner
            || staged.serial != grant.serial
            || staged.consumed
            || authority.staged_serial != Some(grant.serial)
            || authority.reservation.is_some()
            || cell_rows.iter().any(|(index, owner, serial)| {
                *owner != grant.owner
                    || *serial != grant.serial
                    || (!staged.shares_coverage
                        && self.committed.cells[*index].reservations.count != 0)
            })
            || claim_rows
                .iter()
                .any(|claim| claim.owner != grant.owner || claim.serial != grant.serial)
            || entered_index
                .is_some_and(|index| cell_rows.binary_search_by_key(&index, |row| row.0).is_err())
        {
            return Err(ConflictAcquireError::InvalidBundle);
        }
        Ok(ConflictCrossingPreflight {
            cells,
            downstream_claims,
            downstream_claim_count,
            authority_index,
        })
    }

    /// 校验 grant 是否为可消费的纯等待授权，不产生任何变更。
    pub(crate) fn validate_pure_waiting_grant(
        self,
        grant: &ConflictGrant,
    ) -> Result<(), ConflictAcquireError> {
        self.pure_waiting_grant_preflight(grant).map(|_| ())
    }

    pub(super) fn pure_waiting_grant_preflight(
        self,
        grant: &ConflictGrant,
    ) -> Result<PureWaitingGrantPreflight, ConflictAcquireError> {
        let waiting_zone = grant
            .waiting_zone
            .ok_or(ConflictAcquireError::InvalidBundle)?;
        let authority_index = self
            .owner_authority_index(grant.owner)
            .map_err(|_| ConflictAcquireError::InvalidBundle)?;
        let authority = self.owner_at(authority_index).expect("owner authority");
        let staged_index = authority.staged_grant_index;
        let staged = self
            .staged_grants()
            .get(staged_index)
            .ok_or(ConflictAcquireError::InvalidBundle)?;
        if staged.owner != grant.owner
            || staged.serial != grant.serial
            || staged.consumed
            || authority.staged_serial != Some(grant.serial)
            || authority.staged_cell_count != 0
            || authority.staged_downstream_claim_count != 0
            || authority.reservation.is_some()
        {
            return Err(ConflictAcquireError::InvalidBundle);
        }
        Ok(PureWaitingGrantPreflight {
            waiting_zone,
            staged_index,
            authority_index,
        })
    }

    /// 判定在 staged 提交生效后，指定的 enter/clear 转移是否合法。
    pub(crate) fn passage_transition_valid_after_staged_commits(
        self,
        owner: VehicleHandle,
        address: ConflictPassageAddress,
        enter: bool,
        clear: bool,
    ) -> bool {
        let Ok(index) = self.cell_index(address) else {
            return false;
        };
        let cell = &self.committed.cells[index];
        if let Some(row) = self.passage_row_index(owner, index) {
            let stage = self.committed.committed_cells[row].stage;
            return stage != ConflictPassageStage::Cleared
                && (!clear || enter || stage == ConflictPassageStage::Occupied);
        }
        let staged = self.owner_authority(owner).is_some_and(|authority| {
            authority.staged_serial.is_some()
                && (cell.reservations.count == 0
                    || self
                        .staged_grants()
                        .get(authority.staged_grant_index)
                        .is_some_and(|grant| grant.shares_coverage))
                && self
                    .staged_cells()
                    .get(
                        authority.staged_cell_start
                            ..authority.staged_cell_start + authority.staged_cell_count,
                    )
                    .is_some_and(|rows| rows.binary_search_by_key(&index, |row| row.0).is_ok())
        });
        staged && (!clear || enter)
    }

    pub(super) fn owner_authority_index(self, owner: VehicleHandle) -> Result<usize, usize> {
        self.owner_at(owner.index() as usize)
            .filter(|value| value.owner == owner)
            .map(|_| owner.index() as usize)
            .ok_or(self.owner_count())
    }

    pub(super) fn owner_count(self) -> usize {
        self.committed.committed_owners.len() + self.staged_owner_count()
    }

    pub(super) fn committed_owner_index(self, slot: usize) -> Option<usize> {
        self.derived
            .owner_lookup
            .get(slot)
            .copied()
            .flatten()
            .map(|index| index.get() as usize - 1)
    }

    pub(super) fn staged_owner_index(self, slot: usize) -> Option<usize> {
        self.staged_owner_lookup()
            .get(slot)
            .copied()
            .flatten()
            .map(|index| index.get() as usize - 1)
    }

    pub(super) fn owner_at(self, slot: usize) -> Option<ConflictOwnerAuthority> {
        let mut value = if let Some(index) = self.committed_owner_index(slot) {
            let reservation = *self.committed.committed_owners.get(index)?;
            let location = *self.derived.owner_indexes.get(index)?;
            let mut value = ConflictOwnerAuthority::committed(
                reservation,
                location.committed_cell_count,
                location.committed_downstream_claim_count,
            );
            value.committed_cell_start = location.committed_cell_start;
            value.committed_downstream_start = location.committed_downstream_start;
            value.uncleared_cell_count = location.uncleared_cell_count;
            value.pending_commit = false;
            value
        } else {
            let staged = self.staged_owners().get(self.staged_owner_index(slot)?)?;
            ConflictOwnerAuthority::consumed(staged.owner)
        };
        if let Some(staged) = self
            .staged_owner_index(slot)
            .and_then(|index| self.staged_owners().get(index))
        {
            value.staged_serial = staged.staged_serial;
            value.staged_cell_count = staged.staged_cell_count;
            value.staged_downstream_claim_count = staged.staged_downstream_claim_count;
            value.staged_cell_start = staged.staged_cell_start;
            value.staged_downstream_start = staged.staged_downstream_start;
            value.staged_grant_index = staged.staged_grant_index;
            value.pending_commit = staged.pending_commit;
        }
        Some(value)
    }

    pub(super) fn owners(self) -> impl Iterator<Item = ConflictOwnerAuthority> + 'a {
        self.committed
            .committed_owners
            .iter()
            .map(move |owner| {
                self.owner_at(owner.owner.index() as usize)
                    .expect("committed owner")
            })
            .chain(
                self.staged_owners()
                    .iter()
                    .filter(move |owner| {
                        self.committed_owner_index(owner.owner.index() as usize)
                            .is_none()
                    })
                    .map(move |owner| {
                        self.owner_at(owner.owner.index() as usize)
                            .expect("staged owner")
                    }),
            )
    }

    pub(super) fn owner_authority(self, owner: VehicleHandle) -> Option<ConflictOwnerAuthority> {
        self.owner_authority_index(owner)
            .ok()
            .and_then(|slot| self.owner_at(slot))
    }

    pub(crate) fn cell_index(
        self,
        address: ConflictPassageAddress,
    ) -> Result<usize, ConflictAcquireError> {
        self.derived
            .cell_lookup
            .get(&self.derived.addresses, address)
            .ok_or(ConflictAcquireError::InvalidBundle)
    }

    pub(super) fn zone_index(self, zone: ConflictZoneOrdinal) -> usize {
        self.derived
            .zone_heads
            .get(zone.index())
            .map_or(self.derived.addresses.len(), |head| *head as usize)
    }

    /// 与 `zone_index(addresses[cell].zone)` 相同：cell 所在 zone 的首 cell。
    pub(super) fn zone_head(self, cell: usize) -> usize {
        self.zone_index(self.derived.addresses[cell].zone)
    }

    pub(super) fn zone_owned_by_other(
        self,
        zone: ConflictZoneOrdinal,
        owner: VehicleHandle,
    ) -> bool {
        self.zone_committed_by_other(zone, owner) || self.zone_staged_by_other(zone, owner)
    }

    pub(super) fn zone_committed_by_other(
        self,
        zone: ConflictZoneOrdinal,
        owner: VehicleHandle,
    ) -> bool {
        let index = self.zone_index(zone);
        self.committed
            .cells
            .get(index)
            .is_some_and(|cell| cell.zone_committed_owners.held_by_other(owner))
    }

    pub(super) fn zone_staged_by_other(
        self,
        zone: ConflictZoneOrdinal,
        owner: VehicleHandle,
    ) -> bool {
        let index = self.zone_index(zone);
        self.cell_workspace()
            .get(index)
            .is_some_and(|cell| cell.zone_staged_owners.held_by_other(owner))
    }

    /// 只查已提交 owner：资源获取期间已提交表不变，可在获取循环前并行判定。
    pub(crate) fn cells_committed_unavailable(
        self,
        owner: VehicleHandle,
        cells: &[ConflictPassageAddress],
    ) -> bool {
        cells
            .iter()
            .any(|cell| self.zone_committed_by_other(cell.zone(), owner))
    }

    /// 只查本拍暂存 owner；与 `cells_committed_unavailable` 合起来即 `cells_unavailable`。
    pub(crate) fn cells_staged_unavailable(
        self,
        owner: VehicleHandle,
        cells: &[ConflictPassageAddress],
    ) -> bool {
        cells
            .iter()
            .any(|cell| self.zone_staged_by_other(cell.zone(), owner))
    }

    /// 判断候选 cells 中是否存在已被其他 owner 持有的冲突区。
    pub(crate) fn cells_unavailable(
        self,
        owner: VehicleHandle,
        cells: &[ConflictPassageAddress],
    ) -> bool {
        cells
            .iter()
            .any(|cell| self.zone_owned_by_other(cell.zone(), owner))
    }

    /// 只有持有全部且恰好这些普通 passage 的车辆才能作为跟入成员。
    pub(crate) fn holds_ordinary_coverage(
        self,
        owner: VehicleHandle,
        cells: &[ConflictPassageAddress],
    ) -> bool {
        if cells.is_empty() || cells.iter().any(|cell| cell.stream != cells[0].stream) {
            return false;
        }
        let Some(authority) = self.owner_authority(owner) else {
            return false;
        };
        if authority.reservation.is_some() {
            let start = authority.committed_cell_start;
            authority.committed_cell_count == cells.len()
                && self
                    .committed
                    .committed_cells
                    .get(start..start + cells.len())
                    .is_some_and(|rows| {
                        rows.iter()
                            .map(|row| self.derived.addresses[row.cell_index])
                            .eq(cells.iter().copied())
                    })
        } else {
            let start = authority.staged_cell_start;
            authority.staged_serial.is_some()
                && authority.staged_cell_count == cells.len()
                && self
                    .staged_cells()
                    .get(start..start + cells.len())
                    .is_some_and(|rows| {
                        rows.iter()
                            .map(|row| self.derived.addresses[row.0])
                            .eq(cells.iter().copied())
                    })
        }
    }

    pub(crate) fn holds_ordinary_occurrences(
        self,
        owner: VehicleHandle,
        occurrences: &[crate::kernel::tables::ConflictPassageOccurrence],
    ) -> bool {
        let Some(first) = occurrences.first() else {
            return false;
        };
        let Some(authority) = self.owner_authority(owner) else {
            return false;
        };
        let count = if authority.reservation.is_some() {
            authority.committed_cell_count
        } else {
            authority.staged_cell_count
        };
        if count != occurrences.len() {
            return false;
        }
        occurrences.iter().all(|entry| {
            if entry.stream != first.stream {
                return false;
            }
            let Ok(index) = self.cell_index(entry.address()) else {
                return false;
            };
            if authority.reservation.is_some() {
                self.passage_row_index(owner, index).is_some()
            } else {
                self.staged_cells()
                    .get(authority.staged_cell_start..authority.staged_cell_start + count)
                    .is_some_and(|rows| rows.binary_search_by_key(&index, |row| row.0).is_ok())
            }
        })
    }

    /// 每个资源只统计一次当前链成员的持有。跨 stream 或不同 coverage 不能共享。
    pub(crate) fn matches_platoon(
        self,
        members: &[VehicleHandle],
        cells: &[ConflictPassageAddress],
    ) -> bool {
        members
            .windows(2)
            .all(|pair| pair[0].index() < pair[1].index())
            && members
                .iter()
                .all(|owner| self.holds_ordinary_coverage(*owner, cells))
            && cells
                .iter()
                .all(|cell| self.zone_owner_count(cell.zone()) == members.len() as u64)
    }

    pub(in crate::kernel) fn zone_owner_count(self, zone: ConflictZoneOrdinal) -> u64 {
        let zone = self.zone_index(zone);
        let committed = self
            .committed
            .cells
            .get(zone)
            .map_or(0, |cell| cell.zone_committed_owners.count);
        let staged = self
            .cell_workspace()
            .get(zone)
            .map_or(0, |cell| cell.zone_staged_owners.count);
        u64::from(committed) + u64::from(staged)
    }

    /// 测试专用：统计三个分区保留的逻辑字节总数。
    #[cfg(test)]
    pub(crate) fn retained_logical_bytes(self) -> u64 {
        self.committed.retained_logical_bytes()
            + self.derived.retained_logical_bytes()
            + self
                .workspace
                .map_or(0, ConflictWorkspace::retained_logical_bytes)
    }
    pub(super) fn staged_owner_lookup(self) -> &'a [Option<std::num::NonZeroU32>] {
        self.workspace
            .map_or(&[], |workspace| workspace.staged_owner_lookup.as_slice())
    }
    pub(super) fn staged_owners(self) -> &'a [StagedConflictOwner] {
        self.workspace
            .map_or(&[], |workspace| workspace.staged_owners.as_slice())
    }
    pub(super) fn staged_cells(self) -> &'a [(usize, VehicleHandle, u64)] {
        self.workspace
            .map_or(&[], |workspace| workspace.staged_cells.as_slice())
    }
    pub(super) fn staged_downstream(self) -> &'a [OwnedDownstreamClaim] {
        self.workspace
            .map_or(&[], |workspace| workspace.staged_downstream.as_slice())
    }
    pub(super) fn staged_grants(self) -> &'a [StagedGrant] {
        self.workspace
            .map_or(&[], |workspace| workspace.staged_grants.as_slice())
    }
    /// 测试专用：全部 cell 的接近 frontier 快照。
    #[cfg(test)]
    pub(crate) fn approach_frontier_cells(self) -> Vec<ApproachFrontierCell> {
        self.cell_workspace()
            .iter()
            .map(|cell| cell.frontier)
            .collect()
    }

    pub(super) fn cell_workspace(self) -> &'a [ConflictCellWorkspace] {
        self.workspace
            .map_or(&[], |workspace| workspace.cell_workspace.as_slice())
    }
    pub(super) fn staged_owner_count(self) -> usize {
        self.workspace
            .map_or(0, |workspace| workspace.staged_owner_count)
    }
}
