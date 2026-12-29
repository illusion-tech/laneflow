//! 串行阶段的借用能力；准备计算不取得 `&mut TrafficWorld`。

use core::ops::Deref;

use crate::admin::migration_journal::MigrationDeltaJournal;
use crate::kernel::conflict::{ConflictRead, ConflictResolution};
use crate::kernel::state::{CommittedWorldState, DerivedIndexes, TickWorkspace, WorldBindingState};

/// 同一拍初基线的只读投影，不含工作区或管理操作。
#[derive(Clone, Copy)]
pub(crate) struct StepReadView<'a> {
    /// 本拍 P4 授予的横移预约及其已选轨迹，供 P5 所有运动共享。
    pub(crate) handoff_grants: Option<&'a crate::kernel::handoff::execution::HandoffGrants>,
    pub(crate) binding: &'a WorldBindingState,
    pub(crate) committed: &'a CommittedWorldState,
    pub(crate) derived: &'a DerivedIndexes,
    /// 命令路径上的入口 frontier。准入候选名单按需求值格点时读它；步进内部的视图
    /// 不读名单格点，为 `None`。
    pub(crate) contender_frontier: Option<&'a crate::kernel::entry_frontier::FrontierMaintenance>,
    /// 准入预检假定已在路上的新车；它会改变某些来车是否计入时才给出，其余视图为 `None`。
    pub(crate) new_vehicle: Option<NewVehicle<'a>>,
}

/// 还没有提交的新车。
#[derive(Clone, Copy)]
pub(crate) struct NewVehicle<'a> {
    pub(crate) state: &'a crate::VehicleState,
    /// 提交后将得到的更新次序。
    pub(crate) update_sequence: u32,
}

impl<'a> StepReadView<'a> {
    /// 由拍初基线派生 Conflict 只读视图。
    pub(crate) fn conflict_read(self) -> ConflictRead<'a> {
        ConflictRead::committed(&self.committed.conflict, &self.derived.conflict)
    }
}

/// 只读业务状态；唯一的可变操作是 Conflict 容器的受限容量准备。
pub(crate) struct StepCommitted<'a>(&'a mut CommittedWorldState);

impl Deref for StepCommitted<'_> {
    type Target = CommittedWorldState;
    fn deref(&self) -> &Self::Target {
        self.0
    }
}

/// 构建/失效权限由专门接口授予，不提供任意索引写入。
pub(crate) struct StepDerived<'a>(&'a mut DerivedIndexes);

impl Deref for StepDerived<'_> {
    type Target = DerivedIndexes;
    fn deref(&self) -> &Self::Target {
        self.0
    }
}

impl StepDerived<'_> {
    /// 按完整句柄读取 live 序号。准备失败表示序号表分配失败。
    pub(crate) fn live_rank(
        &mut self,
        live: &[crate::VehicleHandle],
        vehicle_slots: usize,
        vehicle: crate::VehicleHandle,
    ) -> Result<Option<u32>, ()> {
        self.0.live_order_index.rank(live, vehicle_slots, vehicle)
    }

    /// 铺好 live 序号表，之后可经只读视图并行查询；分配失败返回 `false`。
    pub(crate) fn prepare_live_rank(
        &mut self,
        live: &[crate::VehicleHandle],
        vehicle_slots: usize,
    ) -> bool {
        self.0.live_order_index.ensure(live, vehicle_slots)
    }
}

impl StepCommitted<'_> {
    /// 在 P7 之前保证本拍新增的所有窗口可一次写入。
    pub(crate) fn reserve_clearance(
        &mut self,
        additional: usize,
    ) -> Result<(), crate::ClearanceError> {
        self.0.conflict.windows.reserve(additional)
    }
    /// 只允许准备稀疏车辆池容量，不能修改目录、运动或控制记录。
    pub(crate) fn prepare_vehicle_storage(
        &mut self,
        updates: &crate::kernel::motion_updates::MotionUpdates,
    ) -> Result<(), crate::StepError> {
        updates.prepare_storage(&mut self.0.vehicles)
    }

    /// 同时借用已验证的只读路线和受限 Conflict 暂存，循环内无须重读路线槽位。
    pub(crate) fn prepare_conflict_for_route<'a>(
        &'a mut self,
        derived: &'a mut StepDerived<'_>,
        workspace: &'a mut crate::kernel::conflict::ConflictWorkspace,
        route: crate::RouteHandle,
    ) -> Option<(
        &'a crate::kernel::tables::CompiledRoute,
        ConflictResolution<'a>,
    )> {
        let compiled = crate::kernel::tables::compiled_route_for_handle(&self.0.routes, route)?;
        Some((
            compiled,
            ConflictResolution::new(&mut self.0.conflict, &mut derived.0.conflict, workspace),
        ))
    }

    /// 对 Conflict 容器做受限容量准备，返回本拍裁决接口。
    pub(crate) fn prepare_conflict<'a>(
        &'a mut self,
        derived: &'a mut StepDerived<'_>,
        workspace: &'a mut crate::kernel::conflict::ConflictWorkspace,
    ) -> ConflictResolution<'a> {
        ConflictResolution::new(&mut self.0.conflict, &mut derived.0.conflict, workspace)
    }
}

/// P2～P6 只允许产生暂存结果；资源提交方法不在此视图中。
pub(crate) struct StepWorkspace<'a> {
    pub(crate) binding: &'a WorldBindingState,
    pub(crate) committed: StepCommitted<'a>,
    pub(crate) derived: StepDerived<'a>,
    pub(crate) workspace: &'a mut TickWorkspace,
    pub(crate) journal_armed: bool,
}

impl StepWorkspace<'_> {
    /// 借用本工作区的拍初基线只读投影。
    pub(crate) fn read_view(&self) -> StepReadView<'_> {
        StepReadView {
            handoff_grants: None,
            binding: self.binding,
            committed: &self.committed,
            derived: &self.derived,
            contender_frontier: None,
            new_vehicle: None,
        }
    }

    /// 含本拍工作区暂存的 Conflict 只读视图。
    pub(crate) fn conflict_read(&self) -> ConflictRead<'_> {
        ConflictRead::new(
            &self.committed.conflict,
            &self.derived.conflict,
            &self.workspace.conflict,
        )
    }
}

/// P7 或两次 step 之间的既有生命周期/恢复边界使用此写视图。
pub(crate) struct CommittedStateMut<'a> {
    pub(crate) binding: &'a WorldBindingState,
    pub(crate) committed: &'a mut CommittedWorldState,
    pub(crate) derived: &'a mut DerivedIndexes,
    pub(crate) workspace: &'a mut TickWorkspace,
    pub(crate) journal: &'a mut Option<MigrationDeltaJournal>,
}

impl CommittedStateMut<'_> {
    /// 该写视图的拍初基线只读投影。
    pub(crate) fn read_view(&self) -> StepReadView<'_> {
        StepReadView {
            handoff_grants: None,
            binding: self.binding,
            committed: self.committed,
            derived: self.derived,
            contender_frontier: None,
            new_vehicle: None,
        }
    }
    /// 由该写视图派生、含工作区暂存的 Conflict 只读视图。
    pub(crate) fn conflict_read(&self) -> ConflictRead<'_> {
        ConflictRead::new(
            &self.committed.conflict,
            &self.derived.conflict,
            &self.workspace.conflict,
        )
    }
}

impl crate::kernel::state::WorldState {
    /// 世界的拍初基线只读投影。
    pub(crate) const fn read_view(&self) -> StepReadView<'_> {
        StepReadView {
            handoff_grants: None,
            binding: &self.binding,
            committed: &self.committed,
            derived: &self.derived,
            contender_frontier: Some(&self.workspace.frontier_maintenance),
            new_vehicle: None,
        }
    }

    /// 进入本拍步进工作区视图；P2～P6 只产生暂存结果。
    pub(crate) fn step_workspace(&mut self) -> StepWorkspace<'_> {
        StepWorkspace {
            binding: &self.binding,
            committed: StepCommitted(&mut self.committed),
            derived: StepDerived(&mut self.derived),
            workspace: &mut self.workspace,
            journal_armed: self.admin.migration_journal.is_some(),
        }
    }

    /// 进入已提交状态写视图；仅 P7 或两次 step 之间的生命周期/恢复边界使用。
    pub(crate) fn committed_mut(&mut self) -> CommittedStateMut<'_> {
        CommittedStateMut {
            binding: &self.binding,
            committed: &mut self.committed,
            derived: &mut self.derived,
            workspace: &mut self.workspace,
            journal: &mut self.admin.migration_journal,
        }
    }
}
