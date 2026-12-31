//! W7 fixed-step Conflict orchestration.
//!
//! 本模块只编排已经由 `conflict`、`tables` 与 `waiting` 拥有的语义原语：静态
//! passage cell 不复制到动态路线，候选先完整求值，再由单写者 arbiter 按稳定键取得
//! 组合资源。tick-local grant 不进入公开状态，也不跨 tick 保留。

mod candidates;
mod commit;
mod consume;
mod decision;
mod finalize;
pub(crate) mod gate_batch;
mod injection;
mod platoon;
mod schedule;
mod stacking;
mod task_view;

/// 只读资源查询只可能违反冲突不变量。真正写入暂存时由访问者另行报告增长失败。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ConflictInvariant;

impl From<ConflictInvariant> for crate::StepError {
    fn from(ConflictInvariant: ConflictInvariant) -> Self {
        Self::ConflictInvariantViolation
    }
}

/// 等待计划与门求值可能在不同位置发现两类不变量错误。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum GateInvariant {
    Waiting,
    Conflict,
}

impl From<GateInvariant> for crate::StepError {
    fn from(error: GateInvariant) -> Self {
        match error {
            GateInvariant::Waiting => Self::WaitingInvariantViolation,
            GateInvariant::Conflict => Self::ConflictInvariantViolation,
        }
    }
}

impl From<ConflictInvariant> for GateInvariant {
    fn from(_: ConflictInvariant) -> Self {
        Self::Conflict
    }
}

pub(crate) use self::decision::{CandidateOrderKey, ConflictCandidate, gate_hop_line_distance};
pub use self::decision::{
    ConflictDecision, ConflictDecisionOutcome, ConflictNoGrantReason, ConflictRouteAnchor,
};
pub(super) use self::decision::{application_stop_barrier, gate_may_be_reached_on_route};
pub(crate) use self::finalize::FinalizedRows;
#[cfg(test)]
pub(crate) use self::injection::*;
pub(super) use self::platoon::covered;
pub(super) use self::schedule::StagedPassages;
pub(crate) use self::schedule::{
    ConflictMotionPlan, ConflictPassageTransition, ConflictSchedule, ConflictTableWrites,
    FinalizePart, PreparedConflictGrant,
};
pub(super) use self::stacking::StackMember;
pub(crate) use self::task_view::CandidateReport;
#[cfg(test)]
use self::{decision::*, task_view::*};

use crate::admin::migration_journal::ConflictOccurrenceJournalLocator;
use crate::kernel::conflict::ConflictAcquireError;
#[cfg(test)]
use crate::{ConflictEligibilityState, VehicleHandle};
use crate::{
    ConflictResourceNoGrant, ConflictYieldOutcome, RouteHandle, StepError, TrafficWorld,
    VehicleState,
};
#[cfg(test)]
use crate::{WorldId, WorldInstallInput};
#[cfg(test)]
use laneflow_static_contract::VehicleProfileOrdinal;

/// 以 `try_reserve` 扩容暂存向量；失败映射为 `StepError::ConflictScratchAllocFailed`。
pub(crate) fn reserve<T>(values: &mut Vec<T>, additional: usize) -> Result<(), StepError> {
    #[cfg(test)]
    if additional > values.capacity() - values.len() {
        crate::kernel::conflict::check_allocation_failpoint()
            .map_err(|_| StepError::ConflictScratchAllocFailed)?;
    }
    values
        .try_reserve(additional)
        .map_err(|_| StepError::ConflictScratchAllocFailed)
}

fn gate_boundary(hop: u32) -> Result<crate::DownstreamRoutePoint, ConflictAcquireError> {
    crate::DownstreamRoutePoint::new(
        hop.checked_add(1)
            .ok_or(ConflictAcquireError::InvalidBundle)?,
        0,
        0,
    )
    .ok_or(ConflictAcquireError::InvalidBundle)
}

fn map_acquire_error(error: ConflictAcquireError) -> Result<ConflictNoGrantReason, StepError> {
    match error {
        ConflictAcquireError::NoGrant(reason) => Ok(match reason {
            ConflictResourceNoGrant::WaitingCycle => ConflictNoGrantReason::WaitingCycle,
            ConflictResourceNoGrant::ConflictOccupied => ConflictNoGrantReason::ConflictOccupied,
            ConflictResourceNoGrant::DownstreamStorageBoundary => {
                ConflictNoGrantReason::DownstreamStorageBoundary
            }
            ConflictResourceNoGrant::DownstreamClaimConflict => {
                ConflictNoGrantReason::DownstreamClaimConflict
            }
        }),
        ConflictAcquireError::InvalidBundle | ConflictAcquireError::Capacity => {
            Err(StepError::ConflictInvariantViolation)
        }
        ConflictAcquireError::ScratchAllocFailed => Err(StepError::ConflictScratchAllocFailed),
    }
}

fn map_yield(outcome: ConflictYieldOutcome) -> Option<ConflictNoGrantReason> {
    match outcome {
        ConflictYieldOutcome::Accepted => None,
        ConflictYieldOutcome::Occupied => Some(ConflictNoGrantReason::ConflictOccupied),
        ConflictYieldOutcome::LagGap => Some(ConflictNoGrantReason::LagGap),
        ConflictYieldOutcome::LeadGap => Some(ConflictNoGrantReason::LeadGap),
        ConflictYieldOutcome::ApproachUnprovable => Some(ConflictNoGrantReason::ApproachUnprovable),
    }
}

const fn no_grant_rank(reason: ConflictNoGrantReason) -> u8 {
    match reason {
        ConflictNoGrantReason::WaitingCapacity | ConflictNoGrantReason::WaitingPhysicalStorage => 0,
        ConflictNoGrantReason::WaitingCycle => 0,
        ConflictNoGrantReason::ConflictOccupied | ConflictNoGrantReason::PlatoonTruncated => 1,
        ConflictNoGrantReason::LagGap => 2,
        ConflictNoGrantReason::ApproachUnprovable => 3,
        ConflictNoGrantReason::LeadGap => 4,
        ConflictNoGrantReason::DownstreamStorageBoundary => 5,
        ConflictNoGrantReason::DownstreamClaimConflict => 6,
    }
}

impl crate::kernel::state::WorldState {
    /// 刚完成 successful tick 的 Conflict 决定批次。
    #[must_use]
    pub fn latest_conflict_decisions(&self) -> &[ConflictDecision] {
        &self.committed.latest_conflict_decisions
    }

    /// 测试专用：执行本拍 Conflict 准备（候选求值与组合仲裁）。
    #[cfg(test)]
    pub(crate) fn prepare_conflict_step(
        &mut self,
        delta_s: f32,
        tick: u64,
        execution: Option<&crate::kernel::execution::ExecutionResources>,
    ) -> Result<(), StepError> {
        self.step_workspace()
            .prepare_conflict_step(delta_s, tick, execution)
    }

    #[cfg(test)]
    fn prepare_conflict_candidates(
        &mut self,
        delta_s: f32,
        tick: u64,
        execution: Option<&crate::kernel::execution::ExecutionResources>,
    ) -> Result<(), StepError> {
        self.step_workspace()
            .prepare_conflict_candidates(delta_s, tick, execution)
    }

    #[cfg(test)]
    fn acquire_conflict_candidates(&mut self, tick: u64) -> Result<(), StepError> {
        self.step_workspace().acquire_conflict_candidates(tick)
    }

    /// 测试专用：验证并定稿本拍 Conflict 提交计划。
    #[cfg(test)]
    pub(crate) fn finalize_conflict_step(
        &mut self,
        updates: &mut [(usize, VehicleState)],
    ) -> Result<(), StepError> {
        let mut columns =
            super::motion_updates::MotionUpdates::from_states(updates, &self.committed.vehicles);
        let result = self.step_workspace().finalize_conflict_step(&mut columns);
        for (index, update) in updates.iter_mut().enumerate() {
            *update = columns.get(index, &self.committed.vehicles);
        }
        result
    }

    /// 测试专用：Conflict 相关 committed 与暂存容量的存续逻辑字节总数。
    #[cfg(test)]
    pub(crate) fn conflict_retained_logical_bytes(&self) -> u64 {
        fn vec_bytes<T>(values: &Vec<T>) -> usize {
            values.capacity().saturating_mul(core::mem::size_of::<T>())
        }
        let bytes = self.conflict_read().retained_logical_bytes() as usize
            + self.workspace.conflict_schedule.retained_logical_bytes()
            + vec_bytes(&self.committed.conflict_eligibility)
            + vec_bytes(&self.workspace.conflict_candidates)
            + vec_bytes(&self.workspace.conflict_candidate_cells)
            + vec_bytes(&self.workspace.conflict_candidate_downstream)
            + vec_bytes(&self.workspace.conflict_cell_work)
            + vec_bytes(&self.workspace.conflict_downstream_work)
            + vec_bytes(&self.workspace.conflict_grants)
            + self.workspace.conflict_motion_by_vehicle.len()
                * core::mem::size_of::<Option<ConflictMotionPlan>>()
            + self.workspace.conflict_next_eligibility.len()
                * core::mem::size_of::<Option<ConflictEligibilityState>>()
            + vec_bytes(&self.workspace.conflict_passage_transitions)
            + vec_bytes(&self.workspace.conflict_changed_owners)
            + self.workspace.waiting_dependencies.retained_logical_bytes() as usize
            + vec_bytes(&self.workspace.conflict_staged_decisions)
            + vec_bytes(&self.workspace.motion_cache)
            + vec_bytes(&self.workspace.motion_cache_spare)
            + vec_bytes(&self.workspace.motion_cursor_rows)
            + vec_bytes(&self.committed.latest_conflict_decisions);
        u64::try_from(bytes).expect("Conflict retained bytes fit u64")
    }
}

impl TrafficWorld {
    /// 刚完成 successful tick 的 Conflict 决定批次。
    ///
    /// # Panics
    ///
    /// 世界因执行 panic 失效后调用会 panic；宿主必须销毁并重新构建世界。
    #[must_use]
    pub fn latest_conflict_decisions(&self) -> &[ConflictDecision] {
        self.execution.assert_usable();
        self.state.latest_conflict_decisions()
    }
}

impl<'a> crate::kernel::phase::StepReadView<'a> {
    /// 把路线内的冲突出现记录编码为迁移日志的稳定 locator。
    pub(crate) fn conflict_journal_locator(
        self,
        route: RouteHandle,
        conflict_occurrence_index: u32,
    ) -> Result<ConflictOccurrenceJournalLocator, ()> {
        let occurrence = self
            .compiled_route(route)
            .and_then(|compiled| compiled.conflicts.get(conflict_occurrence_index as usize))
            .ok_or(())?;
        Ok(ConflictOccurrenceJournalLocator {
            route,
            stream: occurrence.stream.raw(),
            zone: occurrence.zone.raw(),
            passage_local_index: occurrence.passage_local_index,
            entry_route_edge_index: occurrence.entry.route_edge_index,
            entry_progress_mm: occurrence.entry.progress_mm,
            clearance_route_edge_index: occurrence.clearance.route_edge_index,
            clearance_progress_mm: occurrence.clearance.progress_mm,
        })
    }
}

fn route_front_at_or_beyond(state: VehicleState, edge: u32, progress_mm: u32) -> bool {
    (state.route_edge_index, state.progress_mm) >= (edge, progress_mm)
}

#[cfg(test)]
mod permutation_tests;
#[cfg(test)]
#[path = "tests/conflict_tick.rs"]
mod tests;
