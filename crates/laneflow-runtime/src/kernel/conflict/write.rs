use super::downstream::DownstreamRoutePoint;
use super::model::{
    ApproachEstimate, ApproachFrontierCell, ConflictLagReference, ConflictPassageAddress,
};
use super::state::{
    ConflictAcquireError, ConflictCellAuthority, ConflictCellWorkspace, ConflictClearOutcome,
    ConflictCommittedState, ConflictCrossingCommit, ConflictCrossingPreflight,
    ConflictDerivedIndexes, ConflictGrant, ConflictOwnerAuthority, ConflictPassageRange,
    ConflictPassageStage, ConflictReservation, ConflictResourceNoGrant, ConflictWorkspace,
    GrantResourceBundle, OwnedDownstreamClaim, PureWaitingGrantPreflight, ReservedPassage,
    RestoredConflictReservation, StagedGrant,
};
#[cfg(test)]
use super::*;
use super::{ConflictRead, ConflictWrite, reserve_for_len};
use crate::VehicleHandle;
use laneflow_static_contract::{ConflictZoneOrdinal, WaitingZoneOrdinal};

impl<'world> ConflictWrite<'world> {
    /// 构造对三个分区的可变写视图。
    pub(crate) fn new(
        committed: &'world mut ConflictCommittedState,
        derived: &'world mut ConflictDerivedIndexes,
        workspace: &'world mut ConflictWorkspace,
    ) -> Self {
        Self {
            committed,
            derived,
            workspace,
        }
    }

    pub(super) fn read(&self) -> ConflictRead<'_> {
        ConflictRead::new(self.committed, self.derived, self.workspace)
    }

    pub(super) fn crossing_commit_preflight(
        &self,
        grant: &ConflictGrant,
        passage_range: ConflictPassageRange,
        downstream_target: DownstreamRoutePoint,
        entered_passage: Option<ConflictPassageAddress>,
    ) -> Result<ConflictCrossingPreflight, ConflictAcquireError> {
        self.read().crossing_commit_preflight(
            grant,
            passage_range,
            downstream_target,
            entered_passage,
        )
    }

    pub(super) fn pure_waiting_grant_preflight(
        &self,
        grant: &ConflictGrant,
    ) -> Result<PureWaitingGrantPreflight, ConflictAcquireError> {
        self.read().pure_waiting_grant_preflight(grant)
    }

    pub(super) fn owner_authority_index(&self, owner: VehicleHandle) -> Result<usize, usize> {
        self.read().owner_authority_index(owner)
    }

    pub(super) fn owner_count(&self) -> usize {
        self.read().owner_count()
    }

    pub(super) fn committed_owner_index(&self, slot: usize) -> Option<usize> {
        self.read().committed_owner_index(slot)
    }

    pub(super) fn staged_owner_index(&self, slot: usize) -> Option<usize> {
        self.read().staged_owner_index(slot)
    }

    pub(super) fn owner_at(&self, slot: usize) -> Option<ConflictOwnerAuthority> {
        self.read().owner_at(slot)
    }

    pub(super) fn owner_authority(&self, owner: VehicleHandle) -> Option<ConflictOwnerAuthority> {
        self.read().owner_authority(owner)
    }

    pub(super) fn cell_index(
        &self,
        address: ConflictPassageAddress,
    ) -> Result<usize, ConflictAcquireError> {
        self.read().cell_index(address)
    }

    pub(super) fn zone_head(&self, cell: usize) -> usize {
        self.read().zone_head(cell)
    }

    pub(super) fn zone_owned_by_other(
        &self,
        zone: ConflictZoneOrdinal,
        owner: VehicleHandle,
    ) -> bool {
        self.read().zone_owned_by_other(zone, owner)
    }

    /// 在未发布候选世界中安装一个已验证 reservation。全部预留与
    /// bundle 检查复用正常单写者路径；只有 occupancy/cleared 是根据已验证
    /// 车身 footprint 在 commit 后设置的恢复态。
    pub(crate) fn restore_reservation(
        &mut self,
        owner: VehicleHandle,
        restored: RestoredConflictReservation<'_>,
    ) -> Result<ConflictReservation, ConflictAcquireError> {
        let RestoredConflictReservation {
            follower_gap_mm,
            acquired_tick,
            downstream_target,
            passage_range,
            cells,
            downstream,
            duties,
        } = restored;
        if downstream_target.carry_um() != 0
            || downstream_target.route_edge_index() < passage_range.admission_gate_hop()
            || cells.is_empty()
            || downstream.is_empty()
            || cells.iter().all(|cell| cell.cleared)
            || cells
                .windows(2)
                .any(|pair| pair[0].address >= pair[1].address)
            || cells.iter().any(|cell| cell.occupant && cell.cleared)
        {
            return Err(ConflictAcquireError::InvalidBundle);
        }
        let mut addresses = Vec::new();
        reserve_for_len(&mut addresses, cells.len())?;
        addresses.extend(cells.iter().map(|cell| cell.address));
        // 车辆行可以用任意顺序回放。冷装时只允许与已装的相同普通 coverage
        // 合并，整组车辆的物理顺序、终点与硬边界在发布前统一重证。
        let mut members = Vec::new();
        if self.read().cells_committed_unavailable(owner, &addresses) {
            for reservation in &self.committed.committed_owners {
                if self
                    .read()
                    .holds_ordinary_coverage(reservation.owner, &addresses)
                {
                    let required = members
                        .len()
                        .checked_add(1)
                        .ok_or(ConflictAcquireError::Capacity)?;
                    reserve_for_len(&mut members, required)?;
                    members.push(reservation.owner);
                }
            }
            members.sort_unstable_by_key(|member| member.index());
        }
        let grant = self.try_acquire_with_platoon(
            acquired_tick,
            GrantResourceBundle {
                owner,
                follower_gap_mm,
                cells: &addresses,
                downstream,
                duties,
                waiting_entitlement: None,
            },
            &members,
        )?;
        let reservation = self
            .commit_gate_crossing_deferred(grant, passage_range, downstream_target)?
            .reservation;
        self.expire_unconsumed_grants();
        let location = self.owner_authority(owner).expect("restored reservation");
        let start = location.committed_cell_start;
        let rows =
            &mut self.committed.committed_cells[start..start + location.committed_cell_count];
        for (row, restored) in rows.iter_mut().zip(cells) {
            row.stage = if restored.cleared {
                ConflictPassageStage::Cleared
            } else if restored.occupant {
                ConflictPassageStage::Occupied
            } else {
                ConflictPassageStage::Reserved
            };
        }
        let uncleared = cells.iter().filter(|cell| !cell.cleared).count();
        self.update_owner(owner.index() as usize, |authority| {
            authority.uncleared_cell_count = uncleared
        });
        Ok(reservation)
    }

    /// 恢复指定 cell 的滞后基准；`NoHistory` 被拒绝。
    pub(crate) fn restore_lag_reference(
        &mut self,
        address: ConflictPassageAddress,
        reference: ConflictLagReference,
    ) -> Result<(), ConflictAcquireError> {
        if reference == ConflictLagReference::NoHistory {
            return Err(ConflictAcquireError::InvalidBundle);
        }
        let index = self.cell_index(address)?;
        self.ensure_cells()?;
        self.committed.cells[index].lag = reference;
        Ok(())
    }

    /// 清空全部 cell 的接近 frontier。
    pub(crate) fn clear_approach_frontier(&mut self) {
        let workspace = &mut *self.workspace;
        if workspace.frontier_dirty_overflow {
            for cell in &mut workspace.cell_workspace {
                cell.frontier = ApproachFrontierCell::default();
            }
            workspace.frontier_dirty_overflow = false;
        } else {
            // 只有登记过的 cell 可能非空；其余 cell 自铺开起一直是默认值。
            for index in &workspace.frontier_dirty {
                workspace.cell_workspace[*index as usize].frontier =
                    ApproachFrontierCell::default();
            }
        }
        workspace.frontier_dirty.clear();
    }

    /// 登记写过接近 frontier 的 cell；登记表扩容失败时改为下一拍全表清空。
    pub(super) fn note_frontier_dirty(&mut self, cells: impl ExactSizeIterator<Item = usize>) {
        let workspace = &mut *self.workspace;
        if workspace.frontier_dirty_overflow {
            return;
        }
        if workspace.frontier_dirty.try_reserve(cells.len()).is_err() {
            workspace.frontier_dirty_overflow = true;
            return;
        }
        for cell in cells {
            match u32::try_from(cell) {
                Ok(cell) => workspace.frontier_dirty.push(cell),
                Err(_) => {
                    workspace.frontier_dirty_overflow = true;
                    return;
                }
            }
        }
    }

    /// 向指定 cell 的 frontier 插入已归约的接近 owner。
    pub(crate) fn insert_approach_owner_reduced(
        &mut self,
        address: ConflictPassageAddress,
        vehicle: VehicleHandle,
        vehicle_update_sequence: u32,
        estimate: ApproachEstimate,
    ) -> Result<(), ConflictAcquireError> {
        let index = self.cell_index(address)?;
        self.ensure_cells()?;
        self.workspace.cell_workspace[index]
            .frontier
            .insert_owner_reduced(vehicle, vehicle_update_sequence, estimate);
        self.note_frontier_dirty(core::iter::once(index));
        Ok(())
    }

    /// `members` 由调用方用物理顺序、共同路线和下游叠放证明派生，按槽位排序。
    pub(super) fn try_acquire_with_platoon(
        &mut self,
        tick: u64,
        bundle: GrantResourceBundle<'_>,
        members: &[VehicleHandle],
    ) -> Result<ConflictGrant, ConflictAcquireError> {
        if (bundle.cells.is_empty()
            && (bundle.waiting_entitlement.is_none() || !bundle.downstream.is_empty()))
            || (!bundle.cells.is_empty() && bundle.downstream.is_empty())
            || (bundle.cells.is_empty() && !bundle.duties.is_empty())
            || bundle
                .duties
                .iter()
                .any(|duty| duty.beneficiary != bundle.owner)
            || self.owner_authority(bundle.owner).is_some()
        {
            return Err(ConflictAcquireError::InvalidBundle);
        }
        if bundle.waiting_entitlement.is_some_and(|entitlement| {
            entitlement.owner != bundle.owner || entitlement.tick != tick
        }) {
            return Err(ConflictAcquireError::InvalidBundle);
        }
        if !bundle.cells.is_empty() {
            self.ensure_cells()?;
        }
        if !members.is_empty() && !self.read().matches_platoon(members, bundle.cells) {
            return Err(ConflictAcquireError::NoGrant(
                ConflictResourceNoGrant::ConflictOccupied,
            ));
        }
        reserve_for_len(&mut self.workspace.scratch_cell_indices, bundle.cells.len())?;
        self.workspace.scratch_cell_indices.clear();
        for address in bundle.cells {
            #[cfg(test)]
            count_conflict_work(|counts| counts.cell_claim_queries += 1);
            let index = self.cell_index(*address)?;
            if self
                .workspace
                .scratch_cell_indices
                .last()
                .is_some_and(|last| *last >= index)
            {
                return Err(ConflictAcquireError::InvalidBundle);
            }
            if members.is_empty() && self.zone_owned_by_other(address.zone(), bundle.owner) {
                #[cfg(test)]
                count_conflict_work(|counts| counts.collision_rejections += 1);
                return Err(ConflictAcquireError::NoGrant(
                    ConflictResourceNoGrant::ConflictOccupied,
                ));
            }
            self.workspace.scratch_cell_indices.push(index);
        }
        self.derived.ensure_downstream_index(self.committed)?;
        if bundle.downstream.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(ConflictAcquireError::InvalidBundle);
        }
        for interval in bundle.downstream {
            #[cfg(test)]
            count_conflict_work(|counts| counts.downstream_claim_queries += 1);
            let conflicts = |index: &crate::kernel::downstream_index::DownstreamIndex| {
                if members.is_empty() {
                    index.conflicts(*interval, bundle.owner, bundle.follower_gap_mm)
                } else {
                    index.conflicts_except(*interval, bundle.follower_gap_mm, |owner| {
                        owner == bundle.owner
                            || members
                                .binary_search_by_key(&owner.index(), |member| member.index())
                                .is_ok_and(|i| members[i] == owner)
                    })
                }
            };
            if conflicts(&self.derived.downstream_index)
                || conflicts(&self.workspace.staged_downstream_index)
            {
                #[cfg(test)]
                count_conflict_work(|counts| counts.collision_rejections += 1);
                return Err(ConflictAcquireError::NoGrant(
                    ConflictResourceNoGrant::DownstreamClaimConflict,
                ));
            }
        }
        if self.owner_count() >= self.derived.vehicle_capacity {
            return Err(ConflictAcquireError::Capacity);
        }
        let staged_required = self
            .workspace
            .staged_downstream
            .len()
            .checked_add(bundle.downstream.len())
            .ok_or(ConflictAcquireError::Capacity)?;
        let committed_required = self
            .committed
            .committed_downstream
            .len()
            .checked_add(staged_required)
            .ok_or(ConflictAcquireError::Capacity)?;
        let staged_duties_required = self
            .workspace
            .staged_duties
            .len()
            .checked_add(bundle.duties.len())
            .ok_or(ConflictAcquireError::Capacity)?;
        let committed_duties_required = self
            .committed
            .duties
            .len()
            .checked_add(staged_duties_required)
            .ok_or(ConflictAcquireError::Capacity)?;
        let staged_cell_required = self
            .workspace
            .staged_cells
            .len()
            .checked_add(self.workspace.scratch_cell_indices.len())
            .ok_or(ConflictAcquireError::Capacity)?;
        let committed_cell_required = self
            .committed
            .committed_cells
            .len()
            .checked_add(staged_cell_required)
            .ok_or(ConflictAcquireError::Capacity)?;
        let staged_grant_required = self
            .workspace
            .staged_grants
            .len()
            .checked_add(1)
            .ok_or(ConflictAcquireError::Capacity)?;
        let owner_authority_required = self
            .owner_count()
            .checked_add(1)
            .ok_or(ConflictAcquireError::Capacity)?;
        reserve_for_grant(&mut self.workspace.staged_cells, staged_cell_required)?;
        reserve_for_grant(&mut self.committed.committed_cells, committed_cell_required)?;
        reserve_for_grant(&mut self.workspace.staged_grants, staged_grant_required)?;
        let staged_owner_required = self.workspace.staged_owners.len() + 1;
        reserve_for_grant(&mut self.workspace.staged_owners, staged_owner_required)?;
        reserve_for_grant(
            &mut self.committed.committed_owners,
            owner_authority_required,
        )?;
        reserve_for_grant(&mut self.derived.owner_indexes, owner_authority_required)?;
        reserve_for_grant(&mut self.workspace.staged_downstream, staged_required)?;
        reserve_for_grant(&mut self.committed.committed_downstream, committed_required)?;
        reserve_for_len(&mut self.workspace.staged_duties, staged_duties_required)?;
        reserve_for_len(&mut self.committed.duties, committed_duties_required)?;
        reserve_for_len(
            &mut self.derived.owner_lookup,
            self.derived.vehicle_capacity,
        )?;
        reserve_for_len(
            &mut self.workspace.staged_owner_lookup,
            self.derived.vehicle_capacity,
        )?;
        self.derived
            .owner_lookup
            .resize(self.derived.vehicle_capacity, None);
        self.workspace
            .staged_owner_lookup
            .resize(self.derived.vehicle_capacity, None);
        if self
            .derived
            .owner_lookup
            .get(bundle.owner.index() as usize)
            .is_none_or(Option::is_some)
        {
            return Err(ConflictAcquireError::InvalidBundle);
        }
        self.derived.downstream_index.reserve(staged_required)?;
        self.workspace
            .staged_downstream_index
            .reserve(bundle.downstream.len())?;
        u32::try_from(self.workspace.staged_owners.len())
            .ok()
            .and_then(|value| value.checked_add(1))
            .ok_or(ConflictAcquireError::Capacity)?;
        let serial = self
            .workspace
            .next_serial
            .checked_add(1)
            .ok_or(ConflictAcquireError::Capacity)?;
        let mut previous_zone = None;
        for index in self.workspace.scratch_cell_indices.iter().copied() {
            let zone = self.zone_head(index);
            if previous_zone != Some(zone) {
                self.workspace.cell_workspace[zone]
                    .zone_staged_owners
                    .insert(bundle.owner);
                previous_zone = Some(zone);
            }
            self.workspace
                .staged_cells
                .push((index, bundle.owner, serial));
        }
        for interval in bundle.downstream {
            self.workspace.staged_downstream_index.insert(
                *interval,
                bundle.owner,
                bundle.follower_gap_mm,
            );
            self.workspace.staged_downstream.push(OwnedDownstreamClaim {
                owner: bundle.owner,
                follower_gap_mm: bundle.follower_gap_mm,
                interval: *interval,
                serial,
            });
        }
        self.workspace
            .staged_duties
            .extend_from_slice(bundle.duties);
        self.workspace.staged_grants.push(StagedGrant {
            owner: bundle.owner,
            serial,
            consumed: false,
            shares_coverage: !members.is_empty(),
        });
        for member in members {
            if let Some(index) = self.staged_owner_index(member.index() as usize) {
                let grant = self.workspace.staged_owners[index].staged_grant_index;
                self.workspace.staged_grants[grant].shares_coverage = true;
            }
        }
        let mut authority = ConflictOwnerAuthority::staged(
            bundle.owner,
            serial,
            self.workspace.scratch_cell_indices.len(),
            bundle.downstream.len(),
        );
        authority.staged_cell_start =
            self.workspace.staged_cells.len() - self.workspace.scratch_cell_indices.len();
        authority.staged_downstream_start =
            self.workspace.staged_downstream.len() - bundle.downstream.len();
        authority.staged_grant_index = self.workspace.staged_grants.len() - 1;
        let authority_index = self
            .owner_authority_index(bundle.owner)
            .expect_err("validated owner has no authority");
        debug_assert_eq!(authority_index, self.owner_count());
        self.push_owner(authority);
        self.workspace.next_serial = serial;
        Ok(ConflictGrant {
            owner: bundle.owner,
            serial,
            tick,
            waiting_zone: bundle
                .waiting_entitlement
                .map(|entitlement| entitlement.zone),
        })
    }

    /// 消费 grant 建立 reservation，记录已进入 passage 的占用，并统一移动已提交资源行。
    #[cfg(test)]
    pub(crate) fn commit_crossing(
        &mut self,
        grant: ConflictGrant,
        passage_range: ConflictPassageRange,
        entered_passage: ConflictPassageAddress,
        downstream_target: DownstreamRoutePoint,
    ) -> Result<ConflictCrossingCommit, ConflictAcquireError> {
        let owner = grant.owner;
        let result = self.commit_crossing_inner(
            grant,
            passage_range,
            downstream_target,
            Some(entered_passage),
        )?;
        self.flush_crossings();
        assert!(
            self.enter_passage(owner, entered_passage),
            "prevalidated passage entry"
        );
        Ok(result)
    }

    /// Gate crossing 建立 reservation，occupancy 由后续已验证 passage 转移建立。
    /// 所有 crossing 结束后统一移动资源行。
    pub(crate) fn commit_gate_crossing_deferred(
        &mut self,
        grant: ConflictGrant,
        range: ConflictPassageRange,
        downstream_target: DownstreamRoutePoint,
    ) -> Result<ConflictCrossingCommit, ConflictAcquireError> {
        self.commit_crossing_inner(grant, range, downstream_target, None)
    }

    pub(super) fn commit_crossing_inner(
        &mut self,
        grant: ConflictGrant,
        passage_range: ConflictPassageRange,
        downstream_target: DownstreamRoutePoint,
        entered_passage: Option<ConflictPassageAddress>,
    ) -> Result<ConflictCrossingCommit, ConflictAcquireError> {
        let preflight = self.crossing_commit_preflight(
            &grant,
            passage_range,
            downstream_target,
            entered_passage,
        )?;
        let previous = self
            .owner_at(preflight.authority_index)
            .expect("owner authority");
        let mut previous_zone = None;
        for offset in 0..previous.staged_cell_count {
            let (index, _, _) = self.workspace.staged_cells[previous.staged_cell_start + offset];
            self.committed.cells[index].reservations.insert(grant.owner);
            let zone = self.zone_head(index);
            if previous_zone != Some(zone) {
                self.committed.cells[zone]
                    .zone_committed_owners
                    .insert(grant.owner);
                previous_zone = Some(zone);
            }
        }
        let reservation = ConflictReservation {
            owner: grant.owner,
            passage_range,
            downstream_owner: grant.owner,
            downstream_target,
            downstream_claim_count: preflight.downstream_claim_count,
            acquired_tick: grant.tick,
            claim_serial: grant.serial,
        };
        let mut authority = ConflictOwnerAuthority::committed(
            reservation,
            preflight.cells,
            preflight.downstream_claims,
        );
        authority.staged_cell_start = previous.staged_cell_start;
        authority.staged_downstream_start = previous.staged_downstream_start;
        authority.staged_grant_index = previous.staged_grant_index;
        self.replace_owner(preflight.authority_index, authority);
        self.workspace.staged_grants[previous.staged_grant_index].consumed = true;
        Ok(ConflictCrossingCommit {
            reservation,
            waiting_admission: grant.waiting_zone,
        })
    }

    /// 消费纯等待 grant 并释放其 staged 正本，返回等待区。
    pub(crate) fn consume_pure_waiting_grant(
        &mut self,
        grant: ConflictGrant,
    ) -> Result<WaitingZoneOrdinal, ConflictAcquireError> {
        let preflight = self.pure_waiting_grant_preflight(&grant)?;
        self.workspace.staged_grants[preflight.staged_index].consumed = true;
        self.replace_owner(
            preflight.authority_index,
            ConflictOwnerAuthority::consumed(grant.owner),
        );
        Ok(preflight.waiting_zone)
    }

    /// 把 pending commit 的 staged cells 与 downstream claims 移入已提交行，并重排保留者的范围起点。
    pub(crate) fn flush_crossings(&mut self) {
        let mut write = 0;
        let mut previous_resource_owner = None;
        for read in 0..self.workspace.staged_cells.len() {
            let row = self.workspace.staged_cells[read];
            let owner = self.owner_authority_index(row.1).expect("staged owner");
            if self
                .owner_at(owner)
                .expect("owner authority")
                .pending_commit
            {
                if self
                    .committed
                    .committed_cells
                    .last()
                    .is_none_or(|last| last.owner != row.1)
                {
                    {
                        let value = self.committed.committed_cells.len();
                        self.update_owner(owner, |authority| {
                            authority.committed_cell_start = value
                        });
                    }
                }
                self.committed.committed_cells.push(ReservedPassage {
                    cell_index: row.0,
                    owner: row.1,
                    serial: row.2,
                    stage: ConflictPassageStage::Reserved,
                });
                let zone = self.zone_head(row.0);
                if previous_resource_owner != Some((zone, row.1)) {
                    self.workspace.cell_workspace[zone]
                        .zone_staged_owners
                        .remove(row.1);
                    previous_resource_owner = Some((zone, row.1));
                }
            } else {
                if write == 0 || self.workspace.staged_cells[write - 1].1 != row.1 {
                    self.update_owner(owner, |authority| authority.staged_cell_start = write);
                }
                self.workspace.staged_cells[write] = row;
                write += 1;
            }
            #[cfg(test)]
            count_conflict_work(|work| work.commit_resource_visits += 1);
        }
        self.workspace.staged_cells.truncate(write);
        let mut write = 0;
        for read in 0..self.workspace.staged_downstream.len() {
            let row = self.workspace.staged_downstream[read];
            let owner = self.owner_authority_index(row.owner).expect("staged owner");
            if self
                .owner_at(owner)
                .expect("owner authority")
                .pending_commit
            {
                if self
                    .committed
                    .committed_downstream
                    .last()
                    .is_none_or(|last| last.owner != row.owner)
                {
                    {
                        let value = self.committed.committed_downstream.len();
                        self.update_owner(owner, |authority| {
                            authority.committed_downstream_start = value
                        });
                    }
                }
                self.committed.committed_downstream.push(row);
            } else {
                if write == 0 || self.workspace.staged_downstream[write - 1].owner != row.owner {
                    self.update_owner(owner, |authority| authority.staged_downstream_start = write);
                }
                self.workspace.staged_downstream[write] = row;
                write += 1;
            }
            #[cfg(test)]
            count_conflict_work(|work| work.commit_resource_visits += 1);
        }
        if write < self.workspace.staged_downstream.len() {
            self.workspace.staged_downstream.truncate(write);
            self.workspace.reindex_retained_downstream();
            self.derived.downstream_index_dirty = true;
        }
        let mut write = 0;
        for read in 0..self.workspace.staged_duties.len() {
            let duty = self.workspace.staged_duties[read];
            let owner = self
                .owner_authority(duty.beneficiary)
                .expect("staged beneficiary");
            if owner.pending_commit {
                self.committed.insert_duty(duty);
            } else {
                self.workspace.staged_duties[write] = duty;
                write += 1;
            }
            #[cfg(test)]
            count_conflict_work(|work| work.commit_resource_visits += 1);
        }
        self.workspace.staged_duties.truncate(write);
        for authority in &mut self.workspace.staged_owners {
            authority.pending_commit = false;
        }
    }

    /// 提交已完成 crossing 后丢弃全部未消费的 staged 资源与 grant。
    pub(crate) fn expire_unconsumed_grants(&mut self) {
        self.flush_crossings();
        self.discard_staged();
    }

    pub(super) fn discard_staged(&mut self) {
        let mut previous_resource_owner = None;
        for (index, owner, _) in &self.workspace.staged_cells {
            let zone = self.zone_head(*index);
            if previous_resource_owner != Some((zone, *owner)) {
                self.workspace.cell_workspace[zone]
                    .zone_staged_owners
                    .remove(*owner);
                previous_resource_owner = Some((zone, *owner));
            }
        }
        self.workspace.staged_cells.clear();
        self.workspace.staged_downstream.clear();
        self.workspace.staged_duties.clear();
        self.workspace.staged_grants.clear();
        for owner in &self.workspace.staged_owners {
            self.workspace.staged_owner_lookup[owner.owner.index() as usize] = None;
        }
        #[cfg(test)]
        count_conflict_work(|work| work.owner_record_moves += self.workspace.staged_owner_count);
        self.workspace.staged_owners.clear();
        self.workspace.staged_owner_count = 0;
        self.workspace.staged_downstream_index.clear();
    }

    /// 把 owner 已预约的 cell 标记为占用；状态不符时返回 `false`。
    pub(crate) fn enter_passage(
        &mut self,
        owner: VehicleHandle,
        address: ConflictPassageAddress,
    ) -> bool {
        let Ok(index) = self.cell_index(address) else {
            return false;
        };
        let Some(row) = self.read().passage_row_index(owner, index) else {
            return false;
        };
        let stage = &mut self.committed.committed_cells[row].stage;
        if *stage == ConflictPassageStage::Cleared {
            return false;
        }
        *stage = ConflictPassageStage::Occupied;
        true
    }

    /// 测试专用：清空一个已占用 passage，最后净空时立即完成释放压缩。
    #[cfg(test)]
    pub(crate) fn clear_passage(
        &mut self,
        owner: VehicleHandle,
        address: ConflictPassageAddress,
        post_step_time_ms: u64,
    ) -> Option<ConflictClearOutcome> {
        let outcome = self.clear_passage_deferred(owner, address, post_step_time_ms)?;
        if outcome == ConflictClearOutcome::ReservationReleased {
            self.finish_releases();
        }
        Some(outcome)
    }

    /// 清空一个已占用 passage 并记录实际清空时间；最后净空时释放 reservation，压缩推迟到 `finish_releases`。
    pub(crate) fn clear_passage_deferred(
        &mut self,
        owner: VehicleHandle,
        address: ConflictPassageAddress,
        post_step_time_ms: u64,
    ) -> Option<ConflictClearOutcome> {
        let index = self.cell_index(address).ok()?;
        let authority = self.owner_authority_index(owner).ok()?;
        let row = self.read().passage_row_index(owner, index)?;
        if self.committed.committed_cells[row].stage != ConflictPassageStage::Occupied {
            return None;
        }
        self.committed.committed_cells[row].stage = ConflictPassageStage::Cleared;
        self.committed.cells[index].lag = ConflictLagReference::ActualClear(post_step_time_ms);
        self.update_owner(authority, |authority| authority.uncleared_cell_count -= 1);
        if self
            .owner_at(authority)
            .expect("owner authority")
            .uncleared_cell_count
            != 0
        {
            return Some(ConflictClearOutcome::Retained);
        }
        self.clear_owner_cells(authority, None);
        self.remove_owner_authority(authority);
        Some(ConflictClearOutcome::ReservationReleased)
    }

    /// 只遍历该 owner 的连续 cell 段；lag 仅在显式 despawn 时补记。
    pub(super) fn clear_owner_cells(&mut self, authority: usize, release_time: Option<u64>) {
        let authority = self.owner_at(authority).expect("owner authority");
        let mut previous_zone = None;
        for offset in 0..authority.committed_cell_count {
            let row = self.committed.committed_cells[authority.committed_cell_start + offset];
            let cell = &mut self.committed.cells[row.cell_index];
            if let Some(time) = release_time.filter(|_| row.stage != ConflictPassageStage::Cleared)
            {
                cell.lag = ConflictLagReference::ActualClear(time);
            }
            cell.reservations.remove(authority.owner);
            let zone = self.zone_head(row.cell_index);
            if previous_zone != Some(zone) {
                self.committed.cells[zone]
                    .zone_committed_owners
                    .remove(authority.owner);
                previous_zone = Some(zone);
            }
            #[cfg(test)]
            count_conflict_work(|work| work.commit_resource_visits += 1);
        }
        let mut previous_zone = None;
        for offset in 0..authority.staged_cell_count {
            let index = self.workspace.staged_cells[authority.staged_cell_start + offset].0;
            let zone = self.zone_head(index);
            if previous_zone != Some(zone) {
                self.workspace.cell_workspace[zone]
                    .zone_staged_owners
                    .remove(authority.owner);
                previous_zone = Some(zone);
            }
        }
    }

    /// 同拍所有最后净空处理结束后只压缩一次，并同步保留 owner 的范围。
    pub(crate) fn finish_releases(&mut self) {
        let mut write = 0;
        for read in 0..self.committed.committed_cells.len() {
            let row = self.committed.committed_cells[read];
            if let Ok(owner) = self.owner_authority_index(row.owner) {
                if write == 0 || self.committed.committed_cells[write - 1].owner != row.owner {
                    self.update_owner(owner, |authority| authority.committed_cell_start = write);
                }
                self.committed.committed_cells[write] = row;
                write += 1;
            }
            #[cfg(test)]
            count_conflict_work(|work| work.commit_resource_visits += 1);
        }
        self.committed.committed_cells.truncate(write);
        let mut write = 0;
        for read in 0..self.committed.committed_downstream.len() {
            let row = self.committed.committed_downstream[read];
            if let Ok(owner) = self.owner_authority_index(row.owner) {
                if write == 0 || self.committed.committed_downstream[write - 1].owner != row.owner {
                    self.update_owner(owner, |authority| {
                        authority.committed_downstream_start = write
                    });
                }
                self.committed.committed_downstream[write] = row;
                write += 1;
            }
            #[cfg(test)]
            count_conflict_work(|work| work.commit_resource_visits += 1);
        }
        if write < self.committed.committed_downstream.len() {
            self.committed.committed_downstream.truncate(write);
            self.derived.downstream_index_dirty = true;
        }
        // 预约释放后，以它为受益者的义务随之结束。
        let owners = &self.derived.owner_lookup;
        self.committed
            .duties
            .retain(|duty| owners[duty.beneficiary.index() as usize].is_some());
    }

    /// 释放车辆持有的全部 staged 与 committed 冲突裁决权，并为未清 cell 补记清空时间。车辆自己的腾让义务
    /// 同时结束。
    pub(crate) fn release_vehicle(&mut self, owner: VehicleHandle, post_step_time_ms: u64) {
        self.flush_crossings();
        if let Ok(index) = self.owner_authority_index(owner) {
            self.clear_owner_cells(index, Some(post_step_time_ms));
            self.remove_owner_authority(index);
        }
        self.workspace
            .staged_cells
            .retain(|(_, current, _)| *current != owner);
        let staged_before = self.workspace.staged_downstream.len();
        self.workspace
            .staged_downstream
            .retain(|claim| claim.owner != owner);
        if self.workspace.staged_downstream.len() != staged_before {
            self.workspace.reindex_retained_downstream();
        }
        self.committed.duties.retain(|duty| duty.vehicle != owner);
        self.workspace
            .staged_duties
            .retain(|duty| duty.vehicle != owner && duty.beneficiary != owner);
        self.workspace
            .staged_grants
            .retain(|grant| grant.owner != owner);
        for index in 0..self.workspace.staged_cells.len() {
            let row = self.workspace.staged_cells[index];
            if index == 0 || self.workspace.staged_cells[index - 1].1 != row.1 {
                let owner = self
                    .owner_authority_index(row.1)
                    .expect("retained staged owner");
                self.update_owner(owner, |authority| authority.staged_cell_start = index);
            }
        }
        for index in 0..self.workspace.staged_downstream.len() {
            let row = self.workspace.staged_downstream[index];
            if index == 0 || self.workspace.staged_downstream[index - 1].owner != row.owner {
                let owner = self
                    .owner_authority_index(row.owner)
                    .expect("retained staged owner");
                self.update_owner(owner, |authority| authority.staged_downstream_start = index);
            }
        }
        for index in 0..self.workspace.staged_grants.len() {
            let grant = self.workspace.staged_grants[index];
            if let Ok(owner) = self.owner_authority_index(grant.owner) {
                self.update_owner(owner, |authority| authority.staged_grant_index = index);
            }
        }
        self.finish_releases();
    }

    /// journal replacement 保留独立 lag delta 的正本，不伪造 clear。
    pub(crate) fn remove_authority_for_replay(
        &mut self,
        owner: VehicleHandle,
    ) -> Result<(), ConflictAcquireError> {
        if self
            .workspace
            .staged_grants
            .iter()
            .any(|grant| grant.owner == owner)
        {
            return Err(ConflictAcquireError::InvalidBundle);
        }
        if let Ok(index) = self.owner_authority_index(owner) {
            let authority = self.owner_at(index).expect("owner authority");
            if authority.pending_commit || authority.staged_serial.is_some() {
                return Err(ConflictAcquireError::InvalidBundle);
            }
            self.clear_owner_cells(index, None);
            self.remove_owner_authority(index);
            self.finish_releases();
        }
        Ok(())
    }

    pub(super) fn push_owner(&mut self, value: ConflictOwnerAuthority) {
        let slot = value.owner.index() as usize;
        self.workspace.staged_owner_lookup[slot] =
            std::num::NonZeroU32::new(self.workspace.staged_owners.len() as u32 + 1);
        self.workspace.staged_owners.push(value.into());
        self.workspace.staged_owner_count += 1;
    }

    pub(super) fn replace_owner(&mut self, slot: usize, value: ConflictOwnerAuthority) {
        if let Some(reservation) = value.reservation {
            if let Some(index) = self.committed_owner_index(slot) {
                self.committed.committed_owners[index] = reservation;
                self.derived.owner_indexes[index] = value.into();
            } else {
                let index = self.committed.committed_owners.len();
                self.committed.committed_owners.push(reservation);
                self.derived.owner_indexes.push(value.into());
                self.derived.owner_lookup[slot] = std::num::NonZeroU32::new(index as u32 + 1);
                self.workspace.staged_owner_count -= 1;
            }
        }
        if let Some(index) = self.staged_owner_index(slot) {
            self.workspace.staged_owners[index] = value.into();
        }
    }

    pub(super) fn update_owner(
        &mut self,
        slot: usize,
        update: impl FnOnce(&mut ConflictOwnerAuthority),
    ) {
        let mut value = self.owner_at(slot).expect("owner authority");
        update(&mut value);
        self.replace_owner(slot, value);
    }

    pub(super) fn remove_owner_authority(&mut self, slot: usize) {
        let committed = self.committed_owner_index(slot);
        if let Some(index) = committed {
            self.derived.owner_lookup[slot] = None;
            let removed = self.committed.committed_owners.swap_remove(index);
            self.committed.windows.remove(removed.owner);
            self.derived.owner_indexes.swap_remove(index);
            if let Some(moved) = self.committed.committed_owners.get(index) {
                self.derived.owner_lookup[moved.owner.index() as usize] =
                    std::num::NonZeroU32::new(index as u32 + 1);
            }
        }
        if let Some(index) = self.staged_owner_index(slot) {
            self.workspace.staged_owner_lookup[slot] = None;
            self.workspace.staged_owners.swap_remove(index);
            if let Some(moved) = self.workspace.staged_owners.get(index) {
                self.workspace.staged_owner_lookup[moved.owner.index() as usize] =
                    std::num::NonZeroU32::new(index as u32 + 1);
            }
            if committed.is_none() {
                self.workspace.staged_owner_count -= 1;
            }
        }
        #[cfg(test)]
        count_conflict_work(|work| work.owner_record_moves += 1);
    }

    pub(super) fn ensure_cells(&mut self) -> Result<(), ConflictAcquireError> {
        if self.committed.cells.len() == self.derived.conflict_capacity
            && self.workspace.cell_workspace.len() == self.derived.conflict_capacity
        {
            return Ok(());
        }
        if !self.committed.cells.is_empty() || !self.workspace.cell_workspace.is_empty() {
            return Err(ConflictAcquireError::InvalidBundle);
        }
        reserve_for_len(&mut self.committed.cells, self.derived.conflict_capacity)?;
        reserve_for_len(
            &mut self.workspace.cell_workspace,
            self.derived.conflict_capacity,
        )?;
        self.committed.cells.resize(
            self.derived.conflict_capacity,
            ConflictCellAuthority::default(),
        );
        self.workspace.cell_workspace.resize(
            self.derived.conflict_capacity,
            ConflictCellWorkspace::default(),
        );
        Ok(())
    }
}

/// 只为已通过裁决的资源束增长。按实际需要摊还申请，拒绝超额时再试真实总长。
fn reserve_for_grant<T>(values: &mut Vec<T>, required: usize) -> Result<(), ConflictAcquireError> {
    if required <= values.capacity() {
        return Ok(());
    }
    #[cfg(test)]
    super::check_allocation_failpoint()?;
    let additional = required - values.len();
    if grow_grant_table(values, additional) {
        return Ok(());
    }
    // 这八张表的非零大小记录采用 Vec 的最小四项、随后翻倍的增长方式。
    if required < values.capacity().saturating_mul(2).max(4)
        && values.try_reserve_exact(additional).is_ok()
    {
        return Ok(());
    }
    Err(ConflictAcquireError::ScratchAllocFailed)
}

#[inline]
fn grow_grant_table<T>(values: &mut Vec<T>, additional: usize) -> bool {
    #[cfg(test)]
    if REJECT_AMORTIZED.get() {
        return false;
    }
    values.try_reserve(additional).is_ok()
}

#[cfg(test)]
thread_local! {
    static REJECT_AMORTIZED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(test)]
mod grant_growth_tests {
    use super::{ConflictAcquireError, REJECT_AMORTIZED, reserve_for_grant};

    #[test]
    fn grant_growth_uses_spare_capacity_before_charging_a_required_allocation() {
        let mut rows = Vec::with_capacity(4);
        rows.extend([7_u32, 8, 9]);
        super::super::set_allocation_failpoint(Some(0));
        reserve_for_grant(&mut rows, 4).unwrap();
        assert_eq!(
            reserve_for_grant(&mut rows, 5),
            Err(ConflictAcquireError::ScratchAllocFailed)
        );
        assert_eq!(rows, [7, 8, 9]);
        reserve_for_grant(&mut rows, 5).unwrap();
        assert!(rows.capacity() >= 8);
        let capacity = rows.capacity();
        rows.clear();
        reserve_for_grant(&mut rows, 0).unwrap();
        reserve_for_grant(&mut rows, 6).unwrap();
        assert_eq!(rows.capacity(), capacity);
    }

    #[test]
    fn denied_amortized_grant_growth_retries_only_the_actual_need() {
        let mut rows = Vec::with_capacity(4);
        rows.extend([1_u32, 2, 3]);
        REJECT_AMORTIZED.set(true);
        let result = reserve_for_grant(&mut rows, 5);
        let failure = reserve_for_grant(&mut rows, 12);
        REJECT_AMORTIZED.set(false);
        result.unwrap();
        assert_eq!(rows.capacity(), 5);
        assert_eq!(rows, [1, 2, 3]);
        assert_eq!(failure, Err(ConflictAcquireError::ScratchAllocFailed));
        assert_eq!(
            reserve_for_grant(&mut rows, usize::MAX),
            Err(ConflictAcquireError::ScratchAllocFailed)
        );
    }
}
