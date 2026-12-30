use super::model::ConflictPassageAddress;
use super::state::{
    ConflictCellLookup, ConflictCommittedState, ConflictDerivedIndexes, ConflictInstallError,
    ConflictWorkspace, build_zone_heads,
};
#[cfg(test)]
use super::*;
use super::{ConflictArbiter, ConflictRead, ConflictWrite};
use laneflow_static_contract::ParticipantStreamOrdinal;

impl ConflictArbiter {
    /// 从共享静态路网冷安装仲裁器，枚举全部流的 passage 地址并校验唯一性。
    pub(crate) fn install(
        revision: &laneflow_static_network::SharedNetworkRevision,
        vehicle_capacity: usize,
    ) -> Result<Self, ConflictInstallError> {
        let stream_count = revision
            .traffic()
            .entity_counts()
            .count(laneflow_static_contract::EntityKind::ParticipantStream);
        let mut address_count = 0_usize;
        for raw in 0..stream_count {
            let stream = ParticipantStreamOrdinal::from_raw(raw);
            let passages = revision
                .conflict()
                .participant_stream(stream)
                .ok_or(ConflictInstallError::InvalidNetwork)?
                .passages();
            address_count = address_count
                .checked_add(passages.len())
                .ok_or(ConflictInstallError::CapacityOverflow)?;
        }
        let mut addresses = Vec::new();
        addresses
            .try_reserve_exact(address_count)
            .map_err(|_| ConflictInstallError::AllocationFailed)?;
        for raw in 0..stream_count {
            let stream = ParticipantStreamOrdinal::from_raw(raw);
            for (passage_local_index, passage) in revision
                .conflict()
                .participant_stream(stream)
                .ok_or(ConflictInstallError::InvalidNetwork)?
                .passages()
                .iter()
                .enumerate()
            {
                addresses.push(ConflictPassageAddress::new(
                    passage.conflict_zone(),
                    stream,
                    u32::try_from(passage_local_index)
                        .map_err(|_| ConflictInstallError::CapacityOverflow)?,
                ));
            }
        }
        addresses.sort_unstable();
        if addresses.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(ConflictInstallError::InvalidNetwork);
        }
        Self::from_sorted_unique_addresses(addresses, vehicle_capacity, stream_count as usize)
    }

    /// 测试 fixture 沿用共享静态路网的密集 stream/local 形状；不提供第二个生产安装入口。
    #[cfg(test)]
    pub(crate) fn new(
        mut addresses: Vec<ConflictPassageAddress>,
        vehicle_capacity: usize,
    ) -> Result<Self, ConflictAcquireError> {
        addresses.sort_unstable();
        if addresses.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(ConflictAcquireError::InvalidBundle);
        }
        let stream_count = addresses
            .iter()
            .map(|address| address.stream.index())
            .max()
            .map_or(Some(0), |last| last.checked_add(1))
            .ok_or(ConflictAcquireError::Capacity)?;
        Self::from_sorted_unique_addresses(addresses, vehicle_capacity, stream_count).map_err(
            |error| match error {
                ConflictInstallError::InvalidNetwork => ConflictAcquireError::InvalidBundle,
                ConflictInstallError::CapacityOverflow => ConflictAcquireError::Capacity,
                ConflictInstallError::AllocationFailed => ConflictAcquireError::ScratchAllocFailed,
            },
        )
    }

    pub(super) fn from_sorted_unique_addresses(
        addresses: Vec<ConflictPassageAddress>,
        vehicle_capacity: usize,
        stream_count: usize,
    ) -> Result<Self, ConflictInstallError> {
        let conflict_capacity = addresses.len();
        let cell_lookup = ConflictCellLookup::build(&addresses, stream_count)?;
        let zone_heads = build_zone_heads(&addresses)?;
        let addresses = addresses.into_boxed_slice();
        let cells = Vec::new();
        let staged_cells = Vec::new();
        let scratch_cell_indices = Vec::new();
        let committed_cells = Vec::new();
        let staged_downstream = Vec::new();
        let committed_downstream = Vec::new();
        let staged_grants = Vec::new();
        Ok(Self {
            committed: ConflictCommittedState {
                windows: Default::default(),
                clearance_events: Vec::new(),
                cells,
                committed_cells,
                committed_downstream,
                committed_owners: Vec::new(),
                duties: Vec::new(),
            },
            derived: ConflictDerivedIndexes {
                addresses,
                cell_lookup,
                zone_heads,
                owner_indexes: Vec::new(),
                owner_lookup: Vec::new(),
                downstream_index: crate::kernel::downstream_index::DownstreamIndex::default(),
                downstream_index_dirty: true,
                conflict_capacity,
                vehicle_capacity,
            },
            workspace: ConflictWorkspace {
                clearance_events: Vec::new(),
                cell_workspace: Vec::new(),
                frontier_dirty: Vec::new(),
                frontier_dirty_overflow: false,
                staged_cells,
                scratch_cell_indices,
                staged_downstream,
                staged_duties: Vec::new(),
                staged_grants,
                staged_owners: Vec::new(),
                staged_owner_count: 0,
                staged_owner_lookup: Vec::new(),
                staged_downstream_index: crate::kernel::downstream_index::DownstreamIndex::default(
                ),
                next_serial: 0,
            },
        })
    }

    /// 拆出 committed、derived 与 workspace 三个所有者分区。
    pub(crate) fn into_parts(
        self,
    ) -> (
        ConflictCommittedState,
        ConflictDerivedIndexes,
        ConflictWorkspace,
    ) {
        (self.committed, self.derived, self.workspace)
    }

    /// 借用带暂存覆盖层的只读视图。
    pub(crate) fn read(&self) -> ConflictRead<'_> {
        ConflictRead::new(&self.committed, &self.derived, &self.workspace)
    }

    /// 借用三个分区的可变写视图。
    pub(crate) fn write(&mut self) -> ConflictWrite<'_> {
        ConflictWrite::new(&mut self.committed, &mut self.derived, &mut self.workspace)
    }

    /// 测试专用：读取指定 cell 的滞后基准。
    #[cfg(test)]
    pub(crate) fn lag_reference(
        &self,
        address: ConflictPassageAddress,
    ) -> Option<ConflictLagReference> {
        self.read().lag_reference(address)
    }

    /// 按规范 address 序返回迁移所需的 cell 正本。reservation 标记直接来自
    /// arbiter 唯一事实来源，调用方不再为每个 cell 扫描车辆表。
    #[cfg(test)]
    pub(crate) fn migration_rows(
        &self,
    ) -> impl Iterator<Item = (ConflictPassageAddress, ConflictLagReference, bool)> + '_ {
        self.read().migration_rows()
    }

    /// 以一次线性扫描建立 snapshot/cutover 使用的 committed authority 视图。
    ///
    /// `committed_downstream` 的同一 reservation claims 在 commit 时连续追加，
    /// release 只稳定 retain，因此这里同时验证连续性、计数和 serial 归属。
    #[cfg(test)]
    pub(crate) fn persistence_view<'a>(
        &'a self,
        index: &'a mut [Option<CommittedConflictIndexEntry>],
    ) -> Option<ConflictPersistenceView<'a>> {
        self.read().persistence_view(index)
    }

    /// 在已排序的规范地址表中解析唯一 `(zone, stream)` locator。
    ///
    /// 同一 stream 对同一 zone 存在多个 passage 时保持失败关闭；无需为 restore/
    /// cutover 另建常驻或临时索引。
    #[cfg(test)]
    pub(crate) fn unique_address(
        &self,
        zone: ConflictZoneOrdinal,
        stream: ParticipantStreamOrdinal,
    ) -> Option<ConflictPassageAddress> {
        self.read().unique_address(zone, stream)
    }

    /// 测试专用：仲裁器是否完全无任何资源裁决权、暂存与历史。
    #[cfg(test)]
    pub(crate) fn is_empty(&self) -> bool {
        self.read().is_empty()
    }

    /// 测试专用：指定 owner 是否持有任何 staged 或 committed 正本。
    #[cfg(test)]
    pub(crate) fn has_authority(&self, owner: VehicleHandle) -> bool {
        self.read().has_authority(owner)
    }

    /// 测试专用：校验车辆状态与冲突裁决权的一致性。
    #[cfg(test)]
    pub(crate) fn state_valid(&self, state: &crate::VehicleState) -> bool {
        self.read().state_valid(state)
    }

    /// 测试专用：校验全部 owner 正本的行计数、serial 与 cell 归属不变量。
    #[cfg(test)]
    pub(crate) fn authority_owners_valid(
        &self,
        owner_valid: impl FnMut(VehicleHandle) -> bool,
        fixed_delta_time_ms: u64,
    ) -> bool {
        self.read()
            .authority_owners_valid(owner_valid, fixed_delta_time_ms)
    }

    /// 测试专用：按 `parts` 段切开各行表的分段校验；并行预检用同一分解，
    /// 结果须与整体校验一致。
    #[cfg(test)]
    pub(super) fn authority_valid_in_parts(
        &self,
        owner_valid: impl Fn(VehicleHandle) -> bool + Copy,
        fixed_delta_time_ms: u64,
        parts: usize,
    ) -> bool {
        let read = self.read();
        let (cells, owners, committed_cells) = read.authority_row_counts();
        let ranges = |length: usize| {
            let span = length.div_ceil(parts).max(1);
            (0..parts).map(move |part| {
                let start = (part * span).min(length);
                start..(start + span).min(length)
            })
        };
        read.authority_head_valid(owner_valid)
            && ranges(owners).all(|range| read.authority_owner_rows_valid(range, owner_valid))
            && ranges(committed_cells)
                .all(|range| read.authority_committed_cell_rows_valid(range, fixed_delta_time_ms))
            && ranges(cells).try_fold(0_usize, |sum, range| {
                read.authority_cells_valid(range, owner_valid)
                    .map(|reserved| sum + reserved)
            }) == Some(committed_cells)
    }

    /// 测试专用：对 exact yield-target cell 求值占用与间隙结果。
    #[cfg(test)]
    pub(crate) fn evaluate_yield_target(
        &self,
        subject: VehicleHandle,
        target: ConflictPassageAddress,
        now_ms: u64,
        required_lag_ms: u64,
        required_lead_ms: u64,
    ) -> Option<ConflictYieldOutcome> {
        self.read().evaluate_yield_target(
            subject,
            target,
            now_ms,
            required_lag_ms,
            required_lead_ms,
        )
    }

    #[cfg(test)]
    pub(super) fn owner_count(&self) -> usize {
        self.read().owner_count()
    }

    #[cfg(test)]
    pub(super) fn owners(&self) -> impl Iterator<Item = ConflictOwnerAuthority> + '_ {
        self.read().owners()
    }

    /// 测试专用：统计仲裁器三个分区保留的逻辑字节总数。
    #[cfg(test)]
    pub(crate) fn retained_logical_bytes(&self) -> u64 {
        self.read().retained_logical_bytes()
    }

    /// 在未发布候选世界中安装一个已验证 reservation。全部预留与
    /// bundle 检查复用正常单写者路径；只有 occupancy/cleared 是根据已验证
    /// 车身 footprint 在 commit 后设置的恢复态。
    #[cfg(test)]
    pub(crate) fn restore_reservation(
        &mut self,
        owner: VehicleHandle,
        restored: RestoredConflictReservation<'_>,
    ) -> Result<ConflictReservation, ConflictAcquireError> {
        self.write().restore_reservation(owner, restored)
    }

    /// 测试专用：恢复指定 cell 的滞后基准；`NoHistory` 被拒绝。
    #[cfg(test)]
    pub(crate) fn restore_lag_reference(
        &mut self,
        address: ConflictPassageAddress,
        reference: ConflictLagReference,
    ) -> Result<(), ConflictAcquireError> {
        self.write().restore_lag_reference(address, reference)
    }

    /// 测试专用：清空全部 cell 的接近 frontier。
    #[cfg(test)]
    pub(crate) fn clear_approach_frontier(&mut self) {
        self.write().clear_approach_frontier()
    }

    /// 测试专用：向指定 cell 的 frontier 插入已归约的接近 owner。
    #[cfg(test)]
    pub(crate) fn insert_approach_owner_reduced(
        &mut self,
        address: ConflictPassageAddress,
        vehicle: VehicleHandle,
        vehicle_update_sequence: u32,
        estimate: ApproachEstimate,
    ) -> Result<(), ConflictAcquireError> {
        self.write().insert_approach_owner_reduced(
            address,
            vehicle,
            vehicle_update_sequence,
            estimate,
        )
    }

    /// 测试专用：尝试为候选签发组合资源授权。
    #[cfg(test)]
    pub(crate) fn try_acquire(
        &mut self,
        tick: u64,
        bundle: GrantResourceBundle<'_>,
    ) -> Result<ConflictGrant, ConflictAcquireError> {
        self.write().try_acquire_with_platoon(tick, bundle, &[])
    }

    /// 测试专用：消费 grant 建立 reservation，并记录首个已进入 passage 的占用。
    #[cfg(test)]
    pub(crate) fn commit_crossing(
        &mut self,
        grant: ConflictGrant,
        passage_range: ConflictPassageRange,
        entered_passage: ConflictPassageAddress,
        downstream_target: DownstreamRoutePoint,
    ) -> Result<ConflictCrossingCommit, ConflictAcquireError> {
        self.write()
            .commit_crossing(grant, passage_range, entered_passage, downstream_target)
    }

    /// Gate crossing 建立 reservation，occupancy 由后续已验证 passage 转移建立。
    /// 所有 crossing 结束后统一移动资源行。
    #[cfg(test)]
    pub(crate) fn commit_gate_crossing_deferred(
        &mut self,
        grant: ConflictGrant,
        range: ConflictPassageRange,
        downstream_target: DownstreamRoutePoint,
    ) -> Result<ConflictCrossingCommit, ConflictAcquireError> {
        self.write()
            .commit_gate_crossing_deferred(grant, range, downstream_target)
    }

    /// 测试专用：消费纯等待 grant，返回其等待区。
    #[cfg(test)]
    pub(crate) fn consume_pure_waiting_grant(
        &mut self,
        grant: ConflictGrant,
    ) -> Result<WaitingZoneOrdinal, ConflictAcquireError> {
        self.write().consume_pure_waiting_grant(grant)
    }

    /// 测试专用：提交已完成的 crossing 并丢弃本拍未消费的 staged 资源。
    #[cfg(test)]
    pub(crate) fn expire_unconsumed_grants(&mut self) {
        self.write().expire_unconsumed_grants()
    }

    /// 测试专用：把 owner 已预约的 cell 标记为占用。
    #[cfg(test)]
    pub(crate) fn enter_passage(
        &mut self,
        owner: VehicleHandle,
        address: ConflictPassageAddress,
    ) -> bool {
        self.write().enter_passage(owner, address)
    }

    /// 测试专用：清空一个已占用 passage，最后净空时立即完成释放压缩。
    #[cfg(test)]
    pub(crate) fn clear_passage(
        &mut self,
        owner: VehicleHandle,
        address: ConflictPassageAddress,
        post_step_time_ms: u64,
    ) -> Option<ConflictClearOutcome> {
        self.write()
            .clear_passage(owner, address, post_step_time_ms)
    }

    /// 测试专用：清空一个已占用 passage，释放压缩推迟到统一收尾。
    #[cfg(test)]
    pub(crate) fn clear_passage_deferred(
        &mut self,
        owner: VehicleHandle,
        address: ConflictPassageAddress,
        post_step_time_ms: u64,
    ) -> Option<ConflictClearOutcome> {
        self.write()
            .clear_passage_deferred(owner, address, post_step_time_ms)
    }

    /// 同拍所有最后净空处理结束后只压缩一次，并同步保留 owner 的范围。
    #[cfg(test)]
    pub(crate) fn finish_releases(&mut self) {
        self.write().finish_releases()
    }

    /// 测试专用：释放车辆持有的全部冲突与 downstream 正本。
    #[cfg(test)]
    pub(crate) fn release_vehicle(&mut self, owner: VehicleHandle, post_step_time_ms: u64) {
        self.write().release_vehicle(owner, post_step_time_ms)
    }
}
