use super::decision::{
    ConflictCandidate, ConflictDecision, ConflictDecisionOutcome, ConflictRouteAnchor, GateMotion,
    gate_green_column_decision, gate_hop_line_distance,
};
use super::platoon;
use super::{ConflictInvariant, GateInvariant, reserve, route_front_at_or_beyond};
use crate::kernel::conflict::{ConflictCandidateOrderKey, ConflictGrant};
use crate::{
    ConflictPassageAddress, ConflictPassageRange, DownstreamRoutePoint, GatePolicyDecision,
    ManeuverTraversalPhase, ManeuverTraversalState, StepError, VehicleHandle, VehicleState,
    VehicleStatus,
};
use laneflow_static_contract::WaitingZoneOrdinal;

#[cfg(not(test))]
pub(super) const CONSUME_PARALLEL_ROWS: usize = 1_024;
#[cfg(test)]
pub(super) const CONSUME_PARALLEL_ROWS: usize = 1;
pub(super) const CONSUME_MAX_PARTS: usize = 128;

#[cfg(not(test))]
pub(super) const ACQUIRE_PRECHECK_ROWS: usize = 1_024;
#[cfg(test)]
pub(super) const ACQUIRE_PRECHECK_ROWS: usize = 1;
pub(super) const ACQUIRE_PRECHECK_MAX_PARTS: usize = 128;

#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub(super) struct ReadyCandidate {
    pub(super) key: ConflictCandidateOrderKey,
    pub(super) index: usize,
}

/// 全局只比较局部就绪队首。容器位置不改变 Waiting 冻结的前后顺序。
/// 无 Waiting 区的候选按（键, 下标）有序时（准备阶段已排序）不进堆，
/// 按下标顺序流出，与堆顶（各 Waiting 区队首）逐个比较；否则全部进堆。
#[derive(Default)]
pub(crate) struct ConflictSchedule {
    pub(super) platoon: platoon::PlatoonScratch,
    pub(super) ready: std::collections::BinaryHeap<std::cmp::Reverse<ReadyCandidate>>,
    pub(super) successors: Vec<Option<usize>>,
    pub(super) local: Vec<(WaitingZoneOrdinal, u32, usize)>,
    /// 有序流的下一个下标；`None` 表示无 Waiting 区候选全部在堆里。
    pub(super) stream: Option<usize>,
}

impl ConflictSchedule {
    pub(super) fn prepare(
        &mut self,
        candidates: &[ConflictCandidate],
        plans: &[Option<std::num::NonZeroU32>],
    ) -> Result<(), StepError> {
        self.ready.clear();
        self.successors.clear();
        self.local.clear();
        let mut previous: Option<ReadyCandidate> = None;
        let sorted = candidates
            .iter()
            .enumerate()
            .filter(|(_, candidate)| candidate.waiting_zone.is_none())
            .all(|(index, candidate)| {
                let item = ReadyCandidate {
                    key: candidate.key,
                    index,
                };
                previous.replace(item).is_none_or(|before| before <= item)
            });
        self.stream = sorted.then_some(0);
        #[cfg(test)]
        if candidates.len() > self.ready.capacity() {
            crate::kernel::conflict::check_allocation_failpoint()
                .map_err(|_| StepError::ConflictScratchAllocFailed)?;
        }
        self.ready
            .try_reserve(candidates.len())
            .map_err(|_| StepError::ConflictScratchAllocFailed)?;
        reserve(&mut self.successors, candidates.len())?;
        reserve(&mut self.local, candidates.len())?;
        self.successors.resize(candidates.len(), None);
        for (index, candidate) in candidates.iter().enumerate() {
            if let Some(zone) = candidate.waiting_zone {
                let order = plans[candidate.vehicle.index() as usize]
                    .ok_or(StepError::WaitingInvariantViolation)?
                    .get();
                self.local.push((zone, order, index));
            } else if !sorted {
                self.ready.push(std::cmp::Reverse(ReadyCandidate {
                    key: candidate.key,
                    index,
                }));
            }
        }
        self.local.sort_unstable();
        for group in self.local.chunk_by(|left, right| left.0 == right.0) {
            let index = group[0].2;
            self.ready.push(std::cmp::Reverse(ReadyCandidate {
                key: candidates[index].key,
                index,
            }));
            for pair in group.windows(2) {
                self.successors[pair[0].2] = Some(pair[1].2);
            }
        }
        Ok(())
    }

    pub(super) fn next(&mut self, candidates: &[ConflictCandidate]) -> Option<usize> {
        if let Some(start) = self.stream {
            let streamed = candidates[start.min(candidates.len())..]
                .iter()
                .position(|candidate| candidate.waiting_zone.is_none())
                .map(|offset| start + offset);
            let take_stream = match (streamed, self.ready.peek()) {
                (None, _) => false,
                (Some(_), None) => true,
                (Some(index), Some(std::cmp::Reverse(head))) => {
                    ReadyCandidate {
                        key: candidates[index].key,
                        index,
                    } < *head
                }
            };
            if let (true, Some(index)) = (take_stream, streamed) {
                self.stream = Some(index + 1);
                return Some(index);
            }
            self.stream = Some(streamed.unwrap_or(candidates.len()));
        }
        let std::cmp::Reverse(item) = self.ready.pop()?;
        if let Some(index) = self.successors[item.index] {
            self.ready.push(std::cmp::Reverse(ReadyCandidate {
                key: candidates[index].key,
                index,
            }));
        }
        Some(item.index)
    }

    /// 测试专用：调度暂存按容量计的存续逻辑字节数。
    #[cfg(any(test, feature = "execution-evidence"))]
    pub(crate) fn retained_logical_bytes(&self) -> usize {
        let Self {
            ready,
            successors,
            local,
            stream: _,
            platoon,
        } = self;
        platoon.retained_logical_bytes()
            + ready.capacity() * std::mem::size_of::<std::cmp::Reverse<ReadyCandidate>>()
            + successors.capacity() * std::mem::size_of::<Option<usize>>()
            + local.capacity() * std::mem::size_of::<(WaitingZoneOrdinal, u32, usize)>()
    }
}

/// 已通过组合仲裁、等待车辆位置验证后提交的 Conflict grant。
pub(crate) struct PreparedConflictGrant {
    pub(crate) vehicle: VehicleHandle,
    pub(crate) gate_hop: u32,
    pub(crate) reservation: Option<(ConflictPassageRange, DownstreamRoutePoint)>,
    pub(crate) grant: ConflictGrant,
}

impl PreparedConflictGrant {
    pub(crate) fn passage_range(&self) -> Option<ConflictPassageRange> {
        self.reservation.map(|(range, _)| range)
    }
}

/// P4 已签发的通行段只读视图。仲裁前使用空视图，P5 借用冻结的同一组记录。
#[derive(Clone, Copy, Default)]
pub(in crate::kernel) struct StagedPassages<'a> {
    pub(in crate::kernel) motion: &'a [Option<ConflictMotionPlan>],
    pub(in crate::kernel) grants: &'a [PreparedConflictGrant],
}

impl StagedPassages<'_> {
    pub(super) fn range_for(self, vehicle: VehicleHandle) -> Option<ConflictPassageRange> {
        let index = self
            .motion
            .get(vehicle.index() as usize)?
            .as_ref()?
            .grant_index?;
        let grant = self.grants.get(index.get() as usize - 1)?;
        (grant.vehicle == vehicle)
            .then(|| grant.passage_range())
            .flatten()
    }
}

/// 可能为 Some 的车位清单。清单完整时清空表只需清这些位置；容量不足或下标放不进
/// `u32` 时放弃清单（`complete = false`），下次整表清空，不新增可恢复失败。
#[derive(Debug, Default)]
pub(super) struct SlotList {
    pub(super) slots: Vec<u32>,
    pub(super) complete: bool,
}

impl SlotList {
    pub(super) fn note(&mut self, slot: usize) {
        if !self.complete {
            return;
        }
        match u32::try_from(slot) {
            Ok(slot) if self.slots.len() < self.slots.capacity() => self.slots.push(slot),
            _ => self.complete = false,
        }
    }

    /// 清单完整时只把记下的位置清成 `None` 并返回 `true`；否则返回 `false`，由
    /// 调用方整表清空。
    pub(super) fn clear_noted<T>(&self, table: &mut [Option<T>]) -> bool {
        if !self.complete {
            return false;
        }
        for &slot in &self.slots {
            if let Some(entry) = table.get_mut(slot as usize) {
                *entry = None;
            }
        }
        true
    }

    /// 表已全空后重新开始记录；预留失败只放弃清单。
    pub(super) fn restart(&mut self, capacity: usize) {
        self.slots.clear();
        self.complete = self
            .slots
            .try_reserve(capacity.min(u32::MAX as usize))
            .is_ok();
    }
}

/// 两张逐车位暂存表与已提交资格表的稀疏清空账本：每拍只有 Conflict 候选车位
/// 写成 Some，按记下的位置清空，不再整表清零。资格暂存表每拍与已提交表交换，
/// 换回的旧已提交表只在其版本仍等于上拍交换时记下的版本时沿用清单。
#[derive(Debug, Default)]
pub(crate) struct ConflictTableWrites {
    pub(super) motion: SlotList,
    pub(super) next: SlotList,
    pub(super) committed: SlotList,
    pub(super) committed_version: Option<u64>,
}

impl ConflictTableWrites {
    /// 已提交资格表（版本 `version`）中本拍写过资格的车位；清单不完整或版本
    /// 不符时返回 `None`。
    pub(crate) fn committed_slots(&self, version: u64) -> Option<&[u32]> {
        (self.committed.complete && self.committed_version == Some(version))
            .then_some(self.committed.slots.as_slice())
    }

    /// 测试绕过准备阶段直接改写资格暂存表时调用：放弃清单，提交改为整表判空。
    #[cfg(all(test, feature = "placement-fixtures"))]
    pub(crate) fn forget_next_slots(&mut self) {
        self.next.complete = false;
    }

    #[cfg(any(test, feature = "execution-evidence"))]
    pub(crate) fn retained_bytes(&self) -> u64 {
        crate::kernel::state::vec_bytes(&self.motion.slots)
            + crate::kernel::state::vec_bytes(&self.next.slots)
            + crate::kernel::state::vec_bytes(&self.committed.slots)
    }
}

/// 单车本拍的 Conflict 运动决定：Gate hop、结果与 grant 下标。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ConflictMotionPlan {
    pub(crate) gate_hop: u32,
    pub(crate) outcome: ConflictDecisionOutcome,
    pub(crate) grant_index: Option<std::num::NonZeroU32>,
}

/// 单个冲突通行段出现记录的进入/清空转移记录。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ConflictPassageTransition {
    pub(crate) vehicle: VehicleHandle,
    pub(crate) occurrence_index: u32,
    pub(crate) address: ConflictPassageAddress,
    pub(crate) enter: bool,
    pub(crate) clear: bool,
}

/// 少于此资源行数时串行收尾；分段规划的固定开销大于收益。
/// 测试构建取 1，让多线程 fixture 都走并行路径并与串行参考比对。
#[cfg(not(test))]
pub(super) const FINALIZE_PARALLEL_ROWS: usize = 512;
#[cfg(test)]
pub(super) const FINALIZE_PARALLEL_ROWS: usize = 1;
/// 并行收尾的段数上限。
pub(super) const FINALIZE_MAX_PARTS: usize = 128;

#[derive(Clone, Copy, Debug)]
pub(super) struct FinalizeSummary {
    pub(super) reservation_passages: usize,
    pub(super) may_emit_non_entry: bool,
}

/// 一段连续资源行的收尾规划与其按行序排列的暂存决定、通行区间转移。
/// 由执行池持有（只在多线程分发时存在），跨拍保留容量。
#[derive(Debug, Default)]
pub(crate) struct FinalizePart {
    pub(super) rows: Vec<FinalizeRowPlan>,
    pub(super) decisions: Vec<ConflictDecision>,
    pub(super) transitions: Vec<ConflictPassageTransition>,
    /// 仅在本段完成时交付。私有空间不足则丢弃整批摘要。
    pub(super) summary: Option<FinalizeSummary>,
    #[cfg(test)]
    pub(super) deny_growth: bool,
}

#[cfg(feature = "execution-evidence")]
impl FinalizePart {
    pub(crate) fn retained_bytes(&self) -> u64 {
        use crate::kernel::state::vec_bytes;
        vec_bytes(&self.rows) + vec_bytes(&self.decisions) + vec_bytes(&self.transitions)
    }
}

/// 资源行上已提交 reservation 的通行段数之和。
pub(super) fn reservation_passage_total(
    read: crate::kernel::phase::StepReadView<'_>,
    updates: &crate::kernel::motion_updates::MotionUpdates,
    rows: &[crate::kernel::motion_updates::ResourceRow],
) -> usize {
    // 这里只统计拍初预约。本拍新授权由收尾调用方独立计入。
    if read.conflict_read().committed_reservations().is_empty() {
        return 0;
    }
    #[cfg(test)]
    crate::kernel::conflict::count_conflict_work(|counts| {
        counts.reservation_rows_scanned += rows.len();
    });
    rows.iter()
        .map(|row| updates.slot_index(row.index()))
        .filter_map(|slot| read.committed.vehicles.active_handle(slot))
        .filter_map(|handle| read.conflict_reservation(handle))
        .map(|reservation| reservation.passage_range().passage_count() as usize)
        .sum()
}

/// 只有本次私有结果无法存放时，才放弃整批并从收尾入口串行执行。
enum PlanFailure {
    Invalid(GateInvariant),
    Unmaterialized,
}

impl From<ConflictInvariant> for PlanFailure {
    fn from(_: ConflictInvariant) -> Self {
        Self::Invalid(GateInvariant::Conflict)
    }
}

impl From<GateInvariant> for PlanFailure {
    fn from(reason: GateInvariant) -> Self {
        Self::Invalid(reason)
    }
}

#[inline]
fn push_private<T>(
    rows: &mut Vec<T>,
    row: T,
    #[cfg(test)] deny_growth: bool,
) -> Result<(), PlanFailure> {
    if rows.len() == rows.capacity() {
        #[cfg(test)]
        if deny_growth {
            return Err(PlanFailure::Unmaterialized);
        }
        rows.try_reserve(1)
            .map_err(|_| PlanFailure::Unmaterialized)?;
    }
    rows.push(row);
    Ok(())
}

/// 单条资源行的只读收尾结果；`*_end` 是本行在段内决定/转移中的结束下标。
#[derive(Clone, Copy, Debug)]
pub(super) struct FinalizeRowPlan {
    pub(super) index: usize,
    pub(super) handle: VehicleHandle,
    pub(super) status: VehicleStatus,
    pub(super) waiting_membership: Option<crate::WaitingMembership>,
    pub(super) maneuver: Option<ManeuverTraversalState>,
    pub(super) clear_eligibility: bool,
    pub(super) decisions_end: usize,
    pub(super) transitions_end: usize,
    pub(super) error: Option<GateInvariant>,
    /// live 序号表已铺好时在规划段查好的 live 序号；`None` 表示未铺好，
    /// 由落账按 live 序前移查找。
    pub(super) sequence: Option<Option<u32>>,
    /// 规划成功时按 `set_control` 同一规则预先算出的控制记录是否变化。
    pub(super) control_changed: Option<bool>,
}

/// 资源行规划只读的拍初状态与本拍暂存。
pub(super) struct FinalizeView<'a> {
    pub(super) read: crate::kernel::phase::StepReadView<'a>,
    pub(super) conflict: crate::kernel::conflict::ConflictRead<'a>,
    pub(super) grants: &'a [PreparedConflictGrant],
    pub(super) motion_by_vehicle: &'a [Option<ConflictMotionPlan>],
    pub(super) next_eligibility: &'a [Option<crate::ConflictEligibilityState>],
    pub(super) signals: crate::kernel::tick::gate_policy::SignalFrame<'a>,
    pub(super) updates: &'a crate::kernel::motion_updates::MotionUpdates,
}

/// 与串行收尾循环逐项相同的只读规划；更新序号由落账阶段补写。
pub(super) fn plan_resource_row(
    view: &FinalizeView<'_>,
    index: usize,
    part: &mut FinalizePart,
    summary: &mut FinalizeSummary,
) -> Option<FinalizeRowPlan> {
    let vehicles = &view.read.committed.vehicles;
    let row = view.updates.row(index, vehicles);
    let handle = row.source.handle();
    let position = row.position();
    let waiting = crate::kernel::waiting::WaitingTraversalInput {
        route: row.source.route(),
        profile: row.source.profile(),
        position,
        status: row.status(),
        waiting_membership: row.control().waiting,
    };
    let fields = GateMotion {
        handle,
        route: waiting.route,
        profile: waiting.profile,
        previous: row.source.position(),
        next: position,
    };
    let mut plan = FinalizeRowPlan {
        index,
        handle,
        status: waiting.status,
        waiting_membership: waiting.waiting_membership,
        maneuver: None,
        clear_eligibility: false,
        decisions_end: 0,
        transitions_end: 0,
        error: None,
        sequence: view
            .read
            .derived
            .live_order_index
            .prepared_rank(&view.read.committed.live_order, handle),
        control_changed: None,
    };
    let result = (|| -> Result<(), PlanFailure> {
        summary.may_emit_non_entry |= free_gate_decisions(view.read, fields, 0, |decision| {
            push_private(
                &mut part.decisions,
                decision,
                #[cfg(test)]
                part.deny_growth,
            )
        })?;
        let slot = handle.index() as usize;
        let grant_index = view.motion_by_vehicle[slot]
            .and_then(|plan| plan.grant_index)
            .map(|index| index.get() as usize - 1);
        let crossed = grant_index
            .is_some_and(|index| position.route_edge_index > view.grants[index].gate_hop);
        // 越门资格在通行转移检查前失效。后续规划出错时也保留该成功前缀。
        plan.clear_eligibility = crossed;
        let range = grant_index
            .filter(|_| crossed)
            .and_then(|index| view.grants[index].passage_range())
            .or_else(|| {
                view.read
                    .conflict_reservation(handle)
                    .map(|reservation| reservation.passage_range())
            });
        let all_clear = match range {
            Some(range) => {
                let next = view.updates.row(index, vehicles).state();
                passage_transitions(view.read, view.conflict, next, range, |transition| {
                    push_private(
                        &mut part.transitions,
                        transition,
                        #[cfg(test)]
                        part.deny_growth,
                    )
                })?
            }
            None => true,
        };
        let maneuver = if all_clear {
            view.read.derive_waiting_traversal_input(waiting, true)?
        } else {
            Some(ManeuverTraversalState {
                route: waiting.route,
                maneuver_occurrence_index: range
                    .expect("uncleared coverage")
                    .maneuver_occurrence_index(),
                phase: ManeuverTraversalPhase::Clearing {
                    admission_gate_hop: range.expect("uncleared coverage").admission_gate_hop(),
                },
            })
        };
        if (!all_clear && waiting.waiting_membership.is_some())
            || (waiting.status != VehicleStatus::Active
                && (maneuver.is_some() || waiting.waiting_membership.is_some()))
        {
            return Err(ConflictInvariant.into());
        }
        // 越过 Gate 的资格先失效；其余资格按拍后状态与下一时刻信号复核。
        let mut clear = crossed;
        if !crossed && let Some(eligibility) = view.next_eligibility[slot] {
            let mut next = view.updates.row(index, vehicles).state();
            next.maneuver_traversal = maneuver;
            clear = !view.read.conflict_eligibility_valid_with_signals(
                &next,
                eligibility,
                view.signals,
            );
        }
        plan.maneuver = maneuver;
        plan.clear_eligibility = clear;
        plan.control_changed = view.updates.control_changed(
            index,
            plan.status,
            maneuver,
            plan.waiting_membership,
            vehicles,
        );
        Ok(())
    })();
    plan.error = match result {
        Ok(()) => None,
        Err(PlanFailure::Invalid(error)) => Some(error),
        Err(PlanFailure::Unmaterialized) => return None,
    };
    plan.decisions_end = part.decisions.len();
    plan.transitions_end = part.transitions.len();
    Some(plan)
}

/// 一条已授权通行区间在本拍后的进入/清空转移；只读，转移按出现记录顺序交给 `push`。
/// 返回区间是否已全部清空。
pub(super) fn passage_transitions<E: From<ConflictInvariant>>(
    read: crate::kernel::phase::StepReadView<'_>,
    conflict: crate::kernel::conflict::ConflictRead<'_>,
    next: VehicleState,
    range: ConflictPassageRange,
    mut push: impl FnMut(ConflictPassageTransition) -> Result<(), E>,
) -> Result<bool, E> {
    let end = range
        .first_conflict_occurrence_index()
        .checked_add(range.passage_count())
        .ok_or(ConflictInvariant)?;
    let mut all_clear = true;
    for index in range.first_conflict_occurrence_index()..end {
        let occurrence = *read
            .compiled_route(range.route())
            .and_then(|compiled| compiled.conflicts.get(index as usize))
            .ok_or(ConflictInvariant)?;
        let stage = conflict.passage_stage(next.handle, occurrence.address());
        let front_reached = route_front_at_or_beyond(
            next,
            occurrence.entry.route_edge_index,
            occurrence.entry.progress_mm,
        );
        let rear_cleared = crate::kernel::tables::vehicle_rear_at_or_beyond(
            read.binding.revision.traffic().lane_lengths_millimetres(),
            &read
                .compiled_route(range.route())
                .ok_or(ConflictInvariant)?
                .edges,
            next.route_edge_index as usize,
            next.progress_mm,
            next.carry_um,
            next.length_mm,
            occurrence.clearance,
        )
        .ok_or(ConflictInvariant)?;
        let already_cleared = matches!(
            stage,
            Some(crate::kernel::conflict::ConflictPassageStage::Cleared)
        );
        let occupied = matches!(
            stage,
            Some(crate::kernel::conflict::ConflictPassageStage::Occupied)
        );
        let enter = front_reached && !already_cleared && !occupied;
        let clear = rear_cleared && !already_cleared;
        if enter || clear {
            push(ConflictPassageTransition {
                vehicle: next.handle,
                occurrence_index: index,
                address: occurrence.address(),
                enter,
                clear,
            })?;
        }
        all_clear &= already_cleared || rear_cleared;
    }
    Ok(all_clear)
}

/// 按 hop 发射无资源门决定，同时报告正式运动范围内是否触及非入口门。
/// 资源门同样能生成非入口决定。零进度回看的前一门只参与冲突决定。
pub(super) fn free_gate_decisions<E: From<ConflictInvariant>>(
    read: crate::kernel::phase::StepReadView<'_>,
    fields: GateMotion,
    update_sequence: u32,
    mut push: impl FnMut(ConflictDecision) -> Result<(), E>,
) -> Result<bool, E> {
    let previous = fields.previous;
    let next = fields.next;
    let first_hop = if previous.progress_mm == 0 && previous.carry_um == 0 {
        previous.route_edge_index.saturating_sub(1)
    } else {
        previous.route_edge_index
    };
    let compiled =
        crate::kernel::tables::compiled_route_for_handle(&read.committed.routes, fields.route)
            .ok_or(ConflictInvariant)?;
    // 零进度回看已计入 first_hop；同一 hop 内尚未到边尾时没有可定稿 Gate。
    if first_hop == next.route_edge_index
        && compiled.edges.get(first_hop as usize).is_some_and(|edge| {
            next.progress_mm
                < read.binding.revision.traffic().lane_lengths_millimetres()[edge.index()]
        })
    {
        return Ok(false);
    }
    let first = compiled.gate_hops.partition_point({
        #[cfg(test)]
        crate::kernel::route_query_research::note_search("conflict_tick:2059");
        |hop| *hop < first_hop
    });
    let last = compiled.gate_hops.partition_point({
        #[cfg(test)]
        crate::kernel::route_query_research::note_search("conflict_tick:2062");
        |hop| *hop <= next.route_edge_index
    });
    let mut may_emit_non_entry = false;
    for index in first..last {
        let hop = compiled.gate_hops[index];
        let edge = compiled.edges[hop as usize];
        if next.route_edge_index == hop
            && next.progress_mm
                < read.binding.revision.traffic().lane_lengths_millimetres()[edge.index()]
        {
            break;
        }
        let waiting = compiled.waiting.partition_point({
            #[cfg(test)]
            crate::kernel::route_query_research::note_search("conflict_tick:2074");
            |entry| entry.entry_hop < hop
        });
        if compiled
            .waiting
            .get(waiting)
            .is_some_and(|entry| entry.entry_hop == hop)
        {
            continue;
        }
        may_emit_non_entry |= hop >= previous.route_edge_index;
        if compiled.conflict_gate_ranges[hop as usize].len != 0 {
            continue;
        }
        let maneuver = compiled.maneuvers.partition_point({
            #[cfg(test)]
            crate::kernel::route_query_research::note_search("conflict_tick:2085");
            |entry| entry.exit_route_edge_index <= hop
        });
        compiled
            .maneuvers
            .get(maneuver)
            .filter(|entry| entry.entry_route_edge_index <= hop)
            .ok_or(ConflictInvariant)?;
        let gate = compiled.hop_gate[hop as usize].ok_or(ConflictInvariant)?;
        // F1 复审修 1：无资源门的事件发布消费同一有效决定——拍初困境区
        // 豁免的黄灯门如实发布 NotRequired（车辆合法过门），不被纯灯态
        // 误报为 NotEvaluated。
        let tick_start_speed = read
            .committed
            .vehicles
            .state(fields.handle)
            .map(|state| state.speed_mm_s)
            .unwrap_or(0);
        let tick_start_distance = gate_hop_line_distance(compiled, &previous, hop);
        let effective = match read.gate_policy_decision(gate, fields.profile) {
            GatePolicyDecision::DenyAndStop => {
                if tick_start_distance.is_some_and(|mm| {
                    read.gate_yellow_dilemma_exempt(gate, fields.profile, tick_start_speed, mm)
                }) {
                    GatePolicyDecision::Candidate(
                        gate_green_column_decision(read, gate, fields.profile)
                            .map(|decision| match decision {
                                GatePolicyDecision::Candidate(kind) => kind,
                                _ => crate::GateCandidateKind::Permissive,
                            })
                            .unwrap_or(crate::GateCandidateKind::Permissive),
                    )
                } else {
                    GatePolicyDecision::DenyAndStop
                }
            }
            candidate => candidate,
        };
        let outcome = match effective {
            GatePolicyDecision::DenyAndStop => ConflictDecisionOutcome::NotEvaluated,
            GatePolicyDecision::Candidate(_) => ConflictDecisionOutcome::NotRequired,
        };
        push(ConflictDecision {
            vehicle: fields.handle,
            vehicle_update_sequence: update_sequence,
            anchor: ConflictRouteAnchor {
                route: fields.route,
                maneuver_occurrence_index: u32::try_from(maneuver)
                    .map_err(|_| ConflictInvariant)?,
                hop,
            },
            passage: None,
            outcome,
        })?;
    }
    Ok(may_emit_non_entry)
}
