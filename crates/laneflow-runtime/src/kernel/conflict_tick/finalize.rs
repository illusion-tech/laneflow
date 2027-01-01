use super::decision::{
    ConflictDecision, ConflictDecisionOutcome, ConflictNoGrantReason, EvaluatedGate, GateMotion,
    application_stop_barrier, committed_occupied_marks, evaluate_gate_hop, sort_staged_decisions,
};
use super::gate_batch::GateBatch;
use super::platoon;
use super::schedule::{
    ConflictMotionPlan, FINALIZE_MAX_PARTS, FINALIZE_PARALLEL_ROWS, FinalizePart, FinalizeSummary,
    FinalizeView, PreparedConflictGrant, free_gate_decisions, passage_transitions,
    plan_resource_row, reservation_passage_total,
};
use super::{StackMember, map_acquire_error, reserve, stacking};
use crate::kernel::conflict::{GrantResourceBundle, WaitingAdmissionEntitlement};
use crate::kernel::motion_updates::MotionUpdates;
use crate::{
    ConflictPassageRange, ManeuverTraversalPhase, ManeuverTraversalState, StepError, VehicleHandle,
    VehicleState, VehicleStatus,
};
use laneflow_static_network::BoundedDistance;

/// 借用绑定本次收尾。未完成、失败或已重新写入的更新不能交给输出阶段。
#[derive(Clone, Copy)]
pub(crate) struct FinalizedRows<'a> {
    updates: &'a MotionUpdates,
    pub(crate) may_emit_non_entry: bool,
}

impl<'a> FinalizedRows<'a> {
    pub(crate) fn updates(self) -> &'a MotionUpdates {
        self.updates
    }

    /// 绕过 P5 的测试独立按正式顺序构造序号。
    #[cfg(test)]
    pub(crate) fn reference(
        updates: &'a mut MotionUpdates,
        committed: &crate::kernel::state::CommittedWorldState,
    ) -> Self {
        for pos in 0..updates.resource_rows().len() {
            let handle = updates
                .row(updates.resource_rows()[pos].index(), &committed.vehicles)
                .source
                .handle();
            let rank = committed
                .live_order
                .iter()
                .position(|&h| h == handle)
                .expect("live fixture");
            updates.set_resource_sequence(pos, u32::try_from(rank).unwrap());
        }
        Self {
            updates,
            may_emit_non_entry: true,
        }
    }
}

/// 完整索引已在查询时核对代次。缺索引时最多前移一遍，每次从上次命中的下一项开始。
#[inline]
fn resource_sequence(
    live: &[VehicleHandle],
    next: &mut usize,
    handle: VehicleHandle,
    prepared: Option<Option<u32>>,
) -> Result<u32, super::ConflictInvariant> {
    let rank = match prepared {
        Some(Some(rank)) if rank as usize >= *next => rank,
        Some(_) => return Err(super::ConflictInvariant),
        None => {
            while live.get(*next).ok_or(super::ConflictInvariant)? != &handle {
                *next += 1;
            }
            // live 长度由车辆容量限制。
            *next as u32
        }
    };
    *next = rank as usize + 1;
    Ok(rank)
}

#[test]
fn resource_sequence_rejects_stale_missing_duplicate_and_reversed_rows() {
    use crate::kernel::active_order::LiveOrderIndex;
    let live = [
        VehicleHandle::new(2, 3),
        VehicleHandle::new(0, 1),
        VehicleHandle::new(1, 3),
    ];
    let stale = VehicleHandle::new(2, 2);
    for indexed in [false, true] {
        let mut index = LiveOrderIndex::default();
        if indexed {
            index.rank(&live, 3, live[0]).unwrap();
        }
        let rank = |next: &mut usize, handle| {
            resource_sequence(&live, next, handle, index.prepared_rank(&live, handle))
        };
        let mut next = 0;
        assert_eq!(rank(&mut next, live[0]).unwrap(), 0);
        assert_eq!(rank(&mut next, live[2]).unwrap(), 2);
        assert!(rank(&mut next, live[2]).is_err());
        assert!(rank(&mut next, live[1]).is_err());
        assert!(rank(&mut 0, stale).is_err());
    }
    assert!(resource_sequence(&live, &mut 0, live[0], Some(None)).is_err());
    assert_eq!(size_of::<crate::kernel::motion_updates::ResourceRow>(), 8);
}

impl crate::kernel::phase::StepWorkspace<'_> {
    /// 按证明时长重建 approach frontier。已发布近门名单时只重走失效车辆。
    pub(crate) fn rebuild_conflict_frontier(
        &mut self,
        execution: Option<&crate::kernel::execution::ExecutionResources>,
    ) -> Result<(), StepError> {
        // 没有任何 gap profile 时不存在 lead frontier 查询；静态 Conflict cell
        // 仍可能被 protected/uncontrolled 或空 yield coverage 使用。
        crate::kernel::entry_frontier::rebuild(self, execution)
    }

    /// 求值单车在前视窗内到达的各 Gate，生成候选或记录无资源决定。
    pub(crate) fn evaluate_vehicle_gates(
        &mut self,
        state: VehicleState,
        update_sequence: u32,
        active_index: usize,
        delta_s: f32,
        tick: u64,
    ) -> Result<(), StepError> {
        let compiled =
            crate::kernel::tables::compiled_route_for_handle(&self.committed.routes, state.route)
                .ok_or(StepError::ConflictInvariantViolation)?;
        // Route cursor 将上一条边终点规范化为下一条边零点；该位置仍然位于
        // admission Gate boundary，不能因此跳过上一 hop 的正式仲裁。
        let first_possible_hop = if state.progress_mm == 0 && state.carry_um == 0 {
            state.route_edge_index.saturating_sub(1)
        } else {
            state.route_edge_index
        };
        let first_gate = compiled.gate_hops.partition_point({
            #[cfg(test)]
            crate::kernel::route_query_research::note_search("conflict_tick:1482");
            |hop| *hop < first_possible_hop
        });
        let Some(first_hop) = compiled.gate_hops.get(first_gate).copied() else {
            return Ok(());
        };
        let profile = self
            .binding
            .profiles
            .get(state.profile)
            .ok_or(StepError::ConflictInvariantViolation)?;
        let cached = self
            .workspace
            .motion_cache
            .get(active_index)
            .copied()
            .filter(|entry| entry.vehicle == state.handle);
        let horizon = match cached.and_then(|entry| entry.horizon) {
            Some(horizon) => horizon,
            None => crate::kernel::tick::leader_query_horizon(state.speed_mm_s, profile, delta_s)
                .ok_or(StepError::NonFiniteMotion)?,
        };
        let distance = crate::kernel::tables::distance_to_occurrence_start(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            state.route_edge_index as usize,
            state.progress_mm,
            first_hop as usize + 1,
        )
        .ok_or(StepError::ConflictInvariantViolation)?;
        let _gate_count = compiled.gate_hops.len();
        if let Some(entry) = self
            .workspace
            .motion_cache
            .get_mut(active_index)
            .filter(|entry| entry.vehicle == state.handle)
        {
            entry.horizon = Some(horizon);
        }
        if !matches!(distance, BoundedDistance::Finite(mm) if mm <= horizon.front_query_mm) {
            return Ok(());
        }
        let waiting_plan = self
            .workspace
            .waiting_plan_by_vehicle
            .get(state.handle.index() as usize)
            .copied()
            .flatten()
            .and_then(|index| {
                self.workspace
                    .waiting_plans
                    .get(index.get() as usize - 1)
                    .copied()
            });
        let waiting_stop = self.waiting_stop_for(&state)?;
        // R6-1 复审修：拍初已知资源停止目标进申请预览（合同 §3.1.1——申请
        // 预览仅排除本次待申请资源自身的停止目标，其他资源的停止义务仍
        // 有效；本拍不可达的车不得挤占本可通行车辆的 staged claim）。缓
        // 存的 P2 全量版直接复用；最近停止目标恰在本次待申请门上时，循环
        // 内按门排除重算一版。
        let tick_stop = application_stop_barrier(
            self.read_view(),
            &state,
            delta_s,
            compiled,
            profile,
            crate::kernel::conflict::ConflictRead::new(
                &self.committed.conflict,
                &self.derived.conflict,
                &self.workspace.conflict,
            ),
            crate::kernel::tick::ResourceStopOverlay::default(),
        )?;
        let tick_stop_hop = tick_stop.as_ref().map(|barrier| barrier.constraint.hop);
        let mut basis = None;
        let motion = cached
            .and_then(|entry| entry.preview(&self.workspace.motion_previews))
            .and_then(|preview| preview.with_waiting_stop(waiting_stop))
            .or_else(|| {
                self.read_view().preview_active_vehicle_with_basis_output(
                    state,
                    delta_s,
                    waiting_stop,
                    tick_stop,
                    Some(horizon),
                    Some(&mut basis),
                )
            })
            .ok_or(StepError::NonFiniteMotion)?;
        let preview = motion.next;
        let mut gate_motion: Option<crate::kernel::tick::MotionPreview> = None;
        let mut gate_basis = None;
        if let Some(entry) = self
            .workspace
            .motion_cache
            .get_mut(active_index)
            .filter(|entry| entry.vehicle == state.handle)
        {
            entry.set_preview(&mut self.workspace.motion_previews, motion);
            if let Some(basis) = basis {
                entry.basis_index = crate::kernel::tick::store_motion_payload(
                    &mut self.workspace.motion_bases,
                    basis,
                );
            }
        }
        let dispatch_start = compiled
            .gate_hops
            .partition_point(|hop| *hop < first_possible_hop);
        for &gate_hop in &compiled.gate_hops[dispatch_start..] {
            if self
                .read_view()
                .conflict_reservation(state.handle)
                .is_some()
            {
                break;
            }
            let gate_edge = compiled.edges[gate_hop as usize];
            let gate_progress =
                self.binding.revision.traffic().lane_lengths_millimetres()[gate_edge.index()];
            // R6-1：reaches 判定用「排除本门自身停止目标」的预览（合同
            // §3.1.1——本门若获批其停止目标即解除；门上的申请-拒绝流
            // 程保留）。最近停止目标不在本门时排除不改变结果，直接用
            // 全量版。全车每拍至多重算一版（最近停止目标唯一）。
            if tick_stop_hop == Some(gate_hop) && gate_motion.is_none() {
                let barrier = application_stop_barrier(
                    self.read_view(),
                    &state,
                    delta_s,
                    compiled,
                    profile,
                    crate::kernel::conflict::ConflictRead::new(
                        &self.committed.conflict,
                        &self.derived.conflict,
                        &self.workspace.conflict,
                    ),
                    crate::kernel::tick::ResourceStopOverlay {
                        exclude_stop_hop: Some(gate_hop),
                        ..Default::default()
                    },
                )?;
                gate_motion = Some(
                    self.read_view()
                        .preview_active_vehicle_with_basis_output(
                            state,
                            delta_s,
                            waiting_stop,
                            barrier,
                            Some(horizon),
                            Some(&mut gate_basis),
                        )
                        .ok_or(StepError::NonFiniteMotion)?,
                );
            }
            let preview = if tick_stop_hop == Some(gate_hop) {
                gate_motion
                    .as_ref()
                    .expect("excluded preview computed above")
                    .next
            } else {
                preview
            };
            let reaches_gate = preview.route_edge_index > gate_hop
                || (preview.route_edge_index == gate_hop && preview.progress_mm == gate_progress)
                || (state.route_edge_index == gate_hop && state.progress_mm == gate_progress);
            if !reaches_gate {
                break;
            }
            let waiting_index = compiled.waiting.partition_point({
                #[cfg(test)]
                crate::kernel::route_query_research::note_search("conflict_tick:1572");
                |entry| entry.entry_hop < gate_hop
            });
            let waiting = compiled
                .waiting
                .get(waiting_index)
                .copied()
                .filter(|entry| entry.entry_hop == gate_hop);
            if waiting.is_some_and(|entry| {
                state.waiting_membership.is_some_and(|member| {
                    member.waiting_zone == entry.zone && member.release_hop == entry.release_hop
                })
            }) {
                continue;
            }
            // 共用领域段：单 hop Gate 决定求值与分发任务同一实现。
            let gate = evaluate_gate_hop(
                self.read_view(),
                state,
                compiled,
                gate_hop,
                waiting,
                waiting_plan,
            )?;
            if let Some(outcome) = gate.outcome {
                if waiting.is_none() && gate.range.len == 0 {
                    // 无资源决定按最终运动范围输出，避免前方资源拒绝后仍报告未到达的 Gate。
                    if outcome == ConflictDecisionOutcome::NotRequired {
                        continue;
                    }
                    return Ok(());
                }
                reserve(&mut self.workspace.conflict_staged_decisions, 1)?;
                self.workspace
                    .conflict_staged_decisions
                    .push(ConflictDecision {
                        vehicle: state.handle,
                        vehicle_update_sequence: update_sequence,
                        anchor: gate.anchor,
                        passage: gate.passage,
                        outcome,
                    });
                return Ok(());
            }
            return self.prepare_resource_candidate(
                state,
                update_sequence,
                tick,
                EvaluatedGate {
                    anchor: gate.anchor,
                    passage: gate.passage,
                    range: gate.range,
                    kind: gate.kind.expect("outcome=None ⇒ Candidate"),
                    waiting_zone: gate.waiting_zone,
                },
            );
        }
        Ok(())
    }

    /// 按稳定顺序仲裁候选：授予组合资源并暂存本拍决定。
    #[cfg(test)]
    pub(crate) fn acquire_conflict_candidates(&mut self, tick: u64) -> Result<(), StepError> {
        self.acquire_conflict_candidates_with(tick, None)
    }

    pub(super) fn acquire_conflict_candidates_with(
        &mut self,
        tick: u64,
        execution: Option<&crate::kernel::execution::ExecutionResources>,
    ) -> Result<(), StepError> {
        let mut scratch = core::mem::take(&mut self.workspace.conflict_schedule.platoon);
        let result = self.acquire_conflict_candidates_inner(tick, execution, &mut scratch);
        self.workspace.conflict_schedule.platoon = scratch;
        result
    }

    pub(super) fn acquire_conflict_candidates_inner(
        &mut self,
        tick: u64,
        execution: Option<&crate::kernel::execution::ExecutionResources>,
        scratch: &mut platoon::PlatoonScratch,
    ) -> Result<(), StepError> {
        self.workspace.conflict_schedule.prepare(
            &self.workspace.conflict_candidates,
            &self.workspace.waiting_plan_by_vehicle,
        )?;
        self.prepare_waiting_dependencies(true)?;
        let marks = committed_occupied_marks(
            self.conflict_read(),
            &self.workspace.conflict_candidates,
            &self.workspace.conflict_candidate_cells,
            execution,
        );
        #[cfg(test)]
        crate::kernel::conflict::count_conflict_work(|counts| {
            counts.candidates += self.workspace.conflict_candidates.len();
        });
        while let Some(index) = self
            .workspace
            .conflict_schedule
            .next(&self.workspace.conflict_candidates)
        {
            let candidate = self.workspace.conflict_candidates[index];
            let entitlement = candidate
                .waiting_zone
                .map(|zone| WaitingAdmissionEntitlement::new(candidate.vehicle, zone, tick));
            let cycle_clear = if entitlement.is_some() {
                let plan = self.workspace.waiting_plan_by_vehicle
                    [candidate.vehicle.index() as usize]
                    .ok_or(StepError::WaitingInvariantViolation)?
                    .get() as usize
                    - 1;
                self.workspace.waiting_dependencies.stage(plan)?
            } else {
                true
            };
            // 本拍此前接受的候选也参与最高优先级 Occupied 判定。
            // yield target 与申请 passage 共用 zone，zone 摘要覆盖两者。
            let occupied = cycle_clear && {
                let cells = &self.workspace.conflict_candidate_cells
                    [candidate.cells_start..candidate.cells_end];
                match &marks {
                    Some(marks) => {
                        marks[index] != 0
                            || self
                                .conflict_read()
                                .cells_staged_unavailable(candidate.vehicle, cells)
                    }
                    None => self
                        .conflict_read()
                        .cells_unavailable(candidate.vehicle, cells),
                }
            };
            let cells = &self.workspace.conflict_candidate_cells
                [candidate.cells_start..candidate.cells_end];
            let truncation = if occupied {
                let state = self
                    .vehicle_state(candidate.vehicle)
                    .ok_or(StepError::ConflictInvariantViolation)?;
                self.read_view().ordinary_platoon_truncation(
                    state,
                    candidate.anchor.hop,
                    self.conflict_read(),
                )?
            } else {
                None
            };
            let stacked = if truncation == Some(false) {
                self.platoon_storage(candidate, cells, scratch)?
            } else {
                None
            };
            let end = stacked.map(|plan| plan.end()).or(candidate.end);
            let claims = if stacked.is_some() {
                scratch.claims.as_slice()
            } else {
                &self.workspace.conflict_candidate_downstream
                    [candidate.downstream_start..candidate.downstream_end]
            };
            let reason = if !cycle_clear {
                Some(ConflictNoGrantReason::WaitingCycle)
            } else if truncation == Some(true) {
                Some(ConflictNoGrantReason::PlatoonTruncated)
            } else if stacked.is_some() {
                self.platoon_admission_reason(candidate, cells)?
            } else if truncation == Some(false) {
                Some(ConflictNoGrantReason::DownstreamStorageBoundary)
            } else if occupied {
                Some(ConflictNoGrantReason::ConflictOccupied)
            } else {
                candidate.preflight_no_grant
            };
            // 空间条件此前已经成立，再求一次时输入不变，所以一定有计划：没有跟入链时只读拍初已提交状态和静态
            // 路网，不看本拍的授予。
            let handoffs = !self.committed.handoffs.is_empty();
            if stacked.is_none() {
                scratch.members.clear();
                if reason.is_none()
                    && end.is_some_and(|end| end.stacked || handoffs)
                    && self
                        .candidate_storage(candidate, None, &mut scratch.members)?
                        .is_none()
                {
                    return Err(StepError::ConflictInvariantViolation);
                }
            }
            let reason = if reason.is_none()
                && handoffs
                && let Some(end) = end
                && self.handoffs_deny_candidate(
                    candidate.vehicle,
                    end.gap_mm,
                    claims,
                    &scratch.members,
                )? {
                Some(ConflictNoGrantReason::DownstreamClaimConflict)
            } else {
                reason
            };
            let outcome = if let Some(reason) = reason {
                self.workspace.waiting_dependencies.rollback();
                ConflictDecisionOutcome::NoGrant(reason)
            } else {
                let reservation = match (candidate.passage_range, end) {
                    (Some(range), Some(end)) => Some((range, end.target)),
                    (None, None) => None,
                    _ => return Err(StepError::ConflictInvariantViolation),
                };
                scratch.duties.clear();
                // 持有者自己不负义务，所以预留不少于实际写入的项数。
                reserve(&mut scratch.duties, scratch.members.len())?;
                scratch
                    .duties
                    .extend(stacking::duties_owed(&scratch.members));
                let result = self
                    .committed
                    .prepare_conflict(&mut self.derived, &mut self.workspace.conflict)
                    .try_acquire_with_platoon(
                        tick,
                        GrantResourceBundle {
                            owner: candidate.vehicle,
                            follower_gap_mm: end.map_or(0, |end| end.gap_mm),
                            cells: &self.workspace.conflict_candidate_cells
                                [candidate.cells_start..candidate.cells_end],
                            downstream: claims,
                            duties: &scratch.duties,
                            waiting_entitlement: entitlement,
                        },
                        if stacked.is_some() {
                            &scratch.owners
                        } else {
                            &[]
                        },
                    );
                match result {
                    Ok(grant) => {
                        self.workspace
                            .conflict_table_writes
                            .motion
                            .note(candidate.vehicle.index() as usize);
                        self.workspace.conflict_motion_by_vehicle
                            [candidate.vehicle.index() as usize] = Some(ConflictMotionPlan {
                            gate_hop: candidate.anchor.hop,
                            outcome: ConflictDecisionOutcome::Granted,
                            grant_index: std::num::NonZeroU32::new(
                                u32::try_from(self.workspace.conflict_grants.len())
                                    .map_err(|_| StepError::ConflictInvariantViolation)?
                                    + 1,
                            ),
                        });
                        self.activate_waiting_claim(candidate.vehicle, candidate.anchor.hop)?;
                        if entitlement.is_some() {
                            self.workspace.waiting_dependencies.accept();
                        }
                        self.workspace.conflict_grants.push(PreparedConflictGrant {
                            vehicle: candidate.vehicle,
                            gate_hop: candidate.anchor.hop,
                            reservation,
                            grant,
                        });
                        ConflictDecisionOutcome::Granted
                    }
                    Err(error) => {
                        self.workspace.waiting_dependencies.rollback();
                        ConflictDecisionOutcome::NoGrant(map_acquire_error(error)?)
                    }
                }
            };
            self.workspace.conflict_motion_by_vehicle[candidate.vehicle.index() as usize]
                .as_mut()
                .expect("candidate has motion slot")
                .outcome = outcome;
            self.workspace
                .conflict_staged_decisions
                .push(ConflictDecision {
                    vehicle: candidate.vehicle,
                    vehicle_update_sequence: candidate.vehicle_update_sequence,
                    anchor: candidate.anchor,
                    passage: candidate.passage,
                    outcome,
                });
        }
        Ok(())
    }

    /// 已获准的换道是否使候选不能获准：保护与声明重叠或间距不足，或者落在候选和叠放序列成员所需位置
    /// 之后的间距以内（联合设计 §6.6）。
    fn handoffs_deny_candidate(
        &self,
        candidate: VehicleHandle,
        gap_mm: u32,
        claims: &[crate::DownstreamInterval],
        members: &[StackMember],
    ) -> Result<bool, StepError> {
        let invariant = StepError::ConflictInvariantViolation;
        let read = self.read_view();
        for &member in members {
            if read.handoff_inside_gap(member).ok_or(invariant)? {
                return Ok(true);
            }
        }
        read.handoffs_deny_claims(candidate, gap_mm, claims)
            .ok_or(invariant)
    }

    /// 资源仲裁完成后，以最终可达范围输出无资源 Gate 决定；同样覆盖本拍已有 reservation 的车辆。
    #[cfg(test)]
    pub(crate) fn stage_resource_free_gate_decisions(
        &mut self,
        next: &VehicleState,
        update_sequence: u32,
    ) -> Result<bool, StepError> {
        let previous = self
            .vehicle_state(next.handle)
            .ok_or(StepError::ConflictInvariantViolation)?;
        let fields = GateMotion {
            handle: next.handle,
            route: next.route,
            profile: next.profile,
            previous: (&previous).into(),
            next: next.into(),
        };
        let read = crate::kernel::phase::StepReadView {
            handoff_grants: None,
            binding: self.binding,
            committed: &self.committed,
            derived: &self.derived,
            contender_frontier: None,
            new_vehicle: None,
        };
        let out = &mut self.workspace.conflict_staged_decisions;
        free_gate_decisions(read, fields, update_sequence, |decision| {
            reserve(out, 1)?;
            out.push(decision);
            Ok(())
        })
    }

    fn stage_resource_free_gate_fields(
        &mut self,
        fields: GateMotion,
        update_sequence: u32,
        batch: &mut GateBatch,
    ) -> Result<bool, StepError> {
        let read = crate::kernel::phase::StepReadView {
            handoff_grants: None,
            binding: self.binding,
            committed: &self.committed,
            derived: &self.derived,
            contender_frontier: None,
            new_vehicle: None,
        };
        let decisions = &mut self.workspace.conflict_staged_decisions;
        free_gate_decisions(read, fields, update_sequence, |decision| {
            batch.push(decisions, decision);
            Ok(())
        })
    }

    /// 在 mutation boundary 前验证并定稿本拍 Conflict 提交计划。
    #[cfg(test)]
    pub(crate) fn finalize_conflict_step(
        &mut self,
        updates: &mut crate::kernel::motion_updates::MotionUpdates,
    ) -> Result<(), StepError> {
        self.finalize_conflict_step_with(updates, None).map(|_| ())
    }

    /// 同 [`Self::finalize_conflict_step`]；多线程时资源行先并行只读规划，再按行序落账。
    pub(crate) fn finalize_conflict_step_with<'a>(
        &mut self,
        updates: &'a mut MotionUpdates,
        execution: Option<&crate::kernel::execution::ExecutionResources>,
    ) -> Result<FinalizedRows<'a>, StepError> {
        self.workspace.conflict.clearance_events.clear();
        self.workspace.conflict_passage_transitions.clear();
        self.workspace.conflict_changed_owners.clear();
        let grant_passages: usize = self
            .workspace
            .conflict_grants
            .iter()
            .filter_map(PreparedConflictGrant::passage_range)
            .map(|range| range.passage_count() as usize)
            .sum();
        let parallel = execution.filter(|resources| {
            resources.coordinator_parallel()
                && updates.resource_rows().len() >= FINALIZE_PARALLEL_ROWS
        });
        // 私有规划只读，不能完成时在任何共享预留之前切换到串行收尾。
        let planned = if let Some(resources) = parallel {
            self.finalize_resource_rows_parallel(updates, resources, grant_passages)?
        } else {
            None
        };
        let may_emit_non_entry = if let Some(may_emit) = planned {
            may_emit
        } else {
            let mut may_emit = false;
            let reservation_passages =
                reservation_passage_total(self.read_view(), updates, updates.resource_rows());
            let limit = grant_passages
                .checked_add(reservation_passages)
                .ok_or(StepError::ConflictScratchAllocFailed)?;
            self.reserve_finalize_outputs(limit)?;
            let mut batch = GateBatch::new(&mut self.workspace.conflict_staged_decisions);
            // live_order 同时包含 parked/completed，按正式顺序前移。
            let mut update_sequence = 0;
            for resource_index in 0..updates.resource_rows().len() {
                let index = updates.resource_rows()[resource_index].index();
                let row = updates.row(index, &self.committed.vehicles);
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
                let live = &self.committed.live_order;
                let prepared = self.derived.live_order_index.prepared_rank(live, handle);
                #[cfg(test)]
                if super::gate_batch::GATE_GROWTH.get().bad_row == Some(resource_index) {
                    return Err(StepError::ConflictInvariantViolation);
                }
                let sequence = resource_sequence(live, &mut update_sequence, handle, prepared)?;
                updates.set_resource_sequence(resource_index, sequence);
                may_emit |= self.stage_resource_free_gate_fields(fields, sequence, &mut batch)?;
                #[cfg(test)]
                crate::kernel::conflict::count_conflict_work(|counts| {
                    counts.vehicle_grant_lookups += 1
                });
                let grant_index = self.workspace.conflict_motion_by_vehicle
                    [handle.index() as usize]
                    .and_then(|plan| plan.grant_index)
                    .map(|index| index.get() as usize - 1);
                let crossed = grant_index.is_some_and(|index| {
                    position.route_edge_index > self.workspace.conflict_grants[index].gate_hop
                });
                if crossed {
                    self.workspace.conflict_next_eligibility[handle.index() as usize] = None;
                }
                let range = grant_index
                    .filter(|_| crossed)
                    .and_then(|index| self.workspace.conflict_grants[index].passage_range())
                    .or_else(|| {
                        self.conflict_reservation(handle)
                            .map(|reservation| reservation.passage_range())
                    });
                let all_clear = match range {
                    Some(range) => {
                        let next = updates.row(index, &self.committed.vehicles).state();
                        self.stage_passage_transitions(next, range, limit)?
                    }
                    None => true,
                };
                let maneuver = if all_clear {
                    self.read_view()
                        .derive_waiting_traversal_input(waiting, true)?
                } else {
                    Some(ManeuverTraversalState {
                        route: waiting.route,
                        maneuver_occurrence_index: range
                            .expect("uncleared coverage")
                            .maneuver_occurrence_index(),
                        phase: ManeuverTraversalPhase::Clearing {
                            admission_gate_hop: range
                                .expect("uncleared coverage")
                                .admission_gate_hop(),
                        },
                    })
                };
                if (!all_clear && waiting.waiting_membership.is_some())
                    || (waiting.status != VehicleStatus::Active
                        && (maneuver.is_some() || waiting.waiting_membership.is_some()))
                {
                    return Err(StepError::ConflictInvariantViolation);
                }
                let slot = handle.index() as usize;
                if let Some(eligibility) = self.workspace.conflict_next_eligibility[slot] {
                    let mut next = updates.row(index, &self.committed.vehicles).state();
                    next.maneuver_traversal = maneuver;
                    if !self.conflict_eligibility_valid_with_signals(
                        &next,
                        eligibility,
                        self.read_view()
                            .next_signals(&self.workspace.next_signal_aspects),
                    ) {
                        self.workspace.conflict_next_eligibility[slot] = None;
                    }
                }
                updates.set_control(
                    index,
                    waiting.status,
                    maneuver,
                    waiting.waiting_membership,
                    &self.committed.vehicles,
                )?;
            }
            let read = crate::kernel::phase::StepReadView {
                handoff_grants: None,
                binding: self.binding,
                committed: &self.committed,
                derived: &self.derived,
                contender_frontier: None,
                new_vehicle: None,
            };
            batch.finish(read, updates, &mut self.workspace.conflict_staged_decisions)?;
            may_emit
        };

        let now = self.committed.time_ms;
        if !self.binding.turns.gates.is_empty() {
            let end = now
                .checked_add(self.binding.config.fixed_delta_time_ms())
                .ok_or(crate::ClearanceError::Window)?;
            for (owner, windows) in self.committed.conflict.windows.due(end) {
                let state = self
                    .workspace
                    .next_state_by_vehicle
                    .get(owner.index() as usize)
                    .and_then(|i| i.checked_sub(1))
                    .and_then(|i| updates.try_get(i as usize, &self.committed.vehicles))
                    .filter(|(_, state)| state.handle == owner);
                // 没有运动提交时继续持有。只有实际清尾才可记迟到释放。
                let cleared = state.is_some_and(|(_, state)| {
                    !matches!(
                        state.maneuver_traversal.map(|m| m.phase()),
                        Some(ManeuverTraversalPhase::Clearing { .. })
                    )
                });
                if cleared || now < windows.deadline() {
                    let acquired = self
                        .conflict_read()
                        .reservation(owner)
                        .ok_or(crate::ClearanceError::Window)?
                        .acquired_tick();
                    windows.observe(
                        &mut self.workspace.conflict.clearance_events,
                        owner,
                        acquired,
                        now,
                        end,
                        cleared,
                    )?;
                }
            }
        }
        let mut new_windows = 0;
        for prepared in &self.workspace.conflict_grants {
            #[cfg(test)]
            crate::kernel::conflict::count_conflict_work(|counts| counts.grant_update_lookups += 1);
            let index = self.workspace.next_state_by_vehicle[prepared.vehicle.index() as usize]
                .checked_sub(1)
                .ok_or(StepError::ConflictInvariantViolation)? as usize;
            let next = updates
                .try_get(index, &self.committed.vehicles)
                .map(|(_, next)| next)
                .filter(|next| next.handle == prepared.vehicle)
                .ok_or(StepError::ConflictInvariantViolation)?;
            if next.route_edge_index <= prepared.gate_hop {
                continue;
            }
            if !self.binding.turns.gates.is_empty()
                && let Some((range, _)) = prepared.reservation
            {
                let tick = self
                    .committed
                    .tick_index
                    .checked_add(1)
                    .ok_or(crate::ClearanceError::Window)?;
                if let Some(record) =
                    self.binding
                        .crossing_window(&self.committed, range, tick, next.profile)?
                {
                    // 提交先写入所有越门窗口，再处理清空，故同拍清空也要计入。
                    new_windows += 1;
                    let end = tick
                        .checked_mul(self.binding.config.fixed_delta_time_ms())
                        .ok_or(crate::ClearanceError::Window)?;
                    record.observe(
                        &mut self.workspace.conflict.clearance_events,
                        prepared.vehicle,
                        tick,
                        now,
                        end,
                        !matches!(
                            next.maneuver_traversal.map(|m| m.phase()),
                            Some(ManeuverTraversalPhase::Clearing { .. })
                        ),
                    )?;
                }
            }
            match prepared.reservation {
                Some((range, target)) => self
                    .conflict_read()
                    .validate_gate_crossing(&prepared.grant, range, target)
                    .map_err(|_| StepError::ConflictInvariantViolation)?,
                None => self
                    .conflict_read()
                    .validate_pure_waiting_grant(&prepared.grant)
                    .map_err(|_| StepError::ConflictInvariantViolation)?,
            }
        }
        let events = &mut self.workspace.conflict.clearance_events;
        if events.len() > 1 {
            // 存量和本拍新越门合并后按在册顺序发布。槽位会在冷恢复时改变。
            let live = &self.committed.live_order;
            if !self
                .derived
                .prepare_live_rank(live, self.committed.vehicles.len())
            {
                return Err(StepError::ConflictScratchAllocFailed);
            }
            let rank = |e: &crate::ClearanceEvent| {
                self.derived
                    .live_order_index
                    .prepared_rank(live, e.observation.vehicle)
                    .flatten()
            };
            if events.iter().any(|e| rank(e).is_none()) {
                return Err(StepError::ConflictInvariantViolation);
            }
            events.sort_unstable_by_key(|e| (rank(e), e.kind));
        }
        if new_windows != 0 {
            self.committed.reserve_clearance(new_windows)?;
        }
        for transition in self.workspace.conflict_passage_transitions.iter().copied() {
            if !self
                .conflict_read()
                .passage_transition_valid_after_staged_commits(
                    transition.vehicle,
                    transition.address,
                    transition.enter,
                    transition.clear,
                )
            {
                return Err(StepError::ConflictInvariantViolation);
            }
        }

        #[cfg(test)]
        let sparse_sort = crate::kernel::sparse_cost_research::begin(
            4,
            self.workspace.conflict_staged_decisions.len(),
        );
        sort_staged_decisions(
            &mut self.workspace.conflict_staged_decisions,
            &mut self.workspace.conflict_candidate_order,
        );
        #[cfg(test)]
        drop(sparse_sort);

        Ok(FinalizedRows {
            updates,
            may_emit_non_entry,
        })
    }

    /// 预留本拍通行区间转移（及日志开启时的变更 owner）所需容量。
    pub(super) fn reserve_finalize_outputs(
        &mut self,
        transition_capacity: usize,
    ) -> Result<(), StepError> {
        reserve(
            &mut self.workspace.conflict_passage_transitions,
            transition_capacity,
        )?;
        if self.journal_armed {
            reserve(
                &mut self.workspace.conflict_changed_owners,
                transition_capacity
                    .checked_add(self.workspace.conflict_grants.len())
                    .ok_or(StepError::ConflictInvariantViolation)?,
            )?;
        }
        Ok(())
    }

    /// 资源行收尾的并行版本：各段只读规划连续资源行（Gate 定稿决定、通行区间转移、
    /// 机动穿越状态与资格是否失效），协调器再按资源行顺序落账：推进 live 序号、
    /// 补写决定的更新序号、追加转移、清除失效资格并写控制记录。规划只读拍初
    /// 已提交状态与本拍暂存，彼此不依赖；落账顺序与串行循环一致，首错取最早的行。
    /// 仅在开始共享预留前可返回 None。成功时交付本批是否可能生成非入口决定。
    pub(super) fn finalize_resource_rows_parallel(
        &mut self,
        updates: &mut crate::kernel::motion_updates::MotionUpdates,
        resources: &crate::kernel::execution::ExecutionResources,
        grant_passages: usize,
    ) -> Result<Option<bool>, StepError> {
        let rows = updates.resource_rows().len();
        let mut guard = resources
            .finalize_parts()
            .expect("private coordinator buffer");
        let budget = resources
            .dispatch_threads()
            .saturating_mul(4)
            .min(FINALIZE_MAX_PARTS);
        let span = rows.div_ceil(budget);
        let wanted = rows.div_ceil(span);
        let present = guard.len();
        if present < wanted {
            if guard.try_reserve(wanted - present).is_err() {
                return Ok(None);
            }
            guard.resize_with(wanted, FinalizePart::default);
        }
        for (part, output) in guard[..wanted].iter_mut().enumerate() {
            output.rows.clear();
            output.decisions.clear();
            output.transitions.clear();
            if output
                .rows
                .try_reserve((rows - part * span).min(span))
                .is_err()
            {
                return Ok(None);
            }
        }
        {
            let view = FinalizeView {
                read: crate::kernel::phase::StepReadView {
                    handoff_grants: None,
                    binding: self.binding,
                    committed: &self.committed,
                    derived: &self.derived,
                    contender_frontier: None,
                    new_vehicle: None,
                },
                conflict: crate::kernel::conflict::ConflictRead::new(
                    &self.committed.conflict,
                    &self.derived.conflict,
                    &self.workspace.conflict,
                ),
                grants: &self.workspace.conflict_grants,
                motion_by_vehicle: &self.workspace.conflict_motion_by_vehicle,
                next_eligibility: &self.workspace.conflict_next_eligibility,
                signals: self
                    .read_view()
                    .next_signals(&self.workspace.next_signal_aspects),
                updates: &*updates,
            };
            let view = &view;
            // for_each_part 同步遍历每个互斥切片。回调在所有出口覆盖旧摘要，
            // 私有空间不足写 None，正常完成或遇到行错误写 Some，无须逐拍预清。
            resources.for_each_part(&mut guard[..wanted], 1, |part, output| {
                let part_output = &mut output[0];
                let start = part * span;
                let end = (start + span).min(rows);
                let passages = reservation_passage_total(
                    view.read,
                    view.updates,
                    &view.updates.resource_rows()[start..end],
                );
                let mut summary = FinalizeSummary {
                    reservation_passages: passages,
                    may_emit_non_entry: false,
                };
                for resource_index in start..end {
                    let index = view.updates.resource_rows()[resource_index].index();
                    let Some(plan) = plan_resource_row(view, index, part_output, &mut summary)
                    else {
                        #[cfg(test)]
                        {
                            part_output.deny_growth = false;
                        }
                        part_output.summary = None;
                        return;
                    };
                    let failed = plan.error.is_some();
                    part_output.rows.push(plan);
                    if failed {
                        break;
                    }
                }
                part_output.summary = Some(summary);
            });
        }
        // 私有失败时尚未触碰共享输出。只在段汇总中合计决定，无须按行预扫。
        let mut limit = grant_passages;
        let mut additional = Some(0usize);
        let mut valid = true;
        let mut may_emit_non_entry = false;
        for part in &guard[..wanted] {
            let Some(summary) = part.summary else {
                return Ok(None);
            };
            may_emit_non_entry |= summary.may_emit_non_entry;
            limit = limit
                .checked_add(summary.reservation_passages)
                .ok_or(StepError::ConflictScratchAllocFailed)?;
            additional = additional.and_then(|n| n.checked_add(part.decisions.len()));
            valid &= part.rows.last().is_none_or(|row| row.error.is_none());
        }
        self.reserve_finalize_outputs(limit)?;
        let out = &mut self.workspace.conflict_staged_decisions;
        let batch = GateBatch::new(out);
        let prepared = valid && batch.prepare(out, additional);
        let mut update_sequence = 0;
        let mut resource_index = 0;
        for part in guard.iter().take(wanted) {
            let mut decisions_start = 0;
            let mut transitions_start = 0;
            for plan in &part.rows {
                #[cfg(test)]
                if super::gate_batch::GATE_GROWTH.get().bad_row == Some(resource_index) {
                    return Err(StepError::ConflictInvariantViolation);
                }
                let sequence = resource_sequence(
                    &self.committed.live_order,
                    &mut update_sequence,
                    plan.handle,
                    plan.sequence,
                )?;
                debug_assert_eq!(updates.resource_rows()[resource_index].index(), plan.index);
                updates.set_resource_sequence(resource_index, sequence);
                resource_index += 1;
                #[cfg(test)]
                crate::kernel::conflict::count_conflict_work(|counts| {
                    counts.vehicle_grant_lookups += 1
                });
                if prepared {
                    for decision in &part.decisions[decisions_start..plan.decisions_end] {
                        let mut decision = *decision;
                        decision.vehicle_update_sequence = sequence;
                        out.push(decision);
                    }
                }
                if plan.clear_eligibility {
                    self.workspace.conflict_next_eligibility[plan.handle.index() as usize] = None;
                }
                let transitions = &part.transitions[transitions_start..plan.transitions_end];
                let staged = &mut self.workspace.conflict_passage_transitions;
                if transitions.len() > limit - staged.len() {
                    return Err(StepError::ConflictInvariantViolation);
                }
                staged.extend_from_slice(transitions);
                if let Some(error) = plan.error {
                    return Err(error.into());
                }
                decisions_start = plan.decisions_end;
                transitions_start = plan.transitions_end;
                match plan.control_changed {
                    Some(changed) => updates.set_control_changed(
                        plan.index,
                        plan.status,
                        plan.maneuver,
                        plan.waiting_membership,
                        changed,
                    )?,
                    None => updates.set_control(
                        plan.index,
                        plan.status,
                        plan.maneuver,
                        plan.waiting_membership,
                        &self.committed.vehicles,
                    )?,
                }
            }
        }
        #[cfg(test)]
        batch.check_required(
            out.len(),
            if prepared {
                0
            } else {
                additional.unwrap_or(usize::MAX)
            },
        )?;
        if !prepared {
            return Err(StepError::ConflictScratchAllocFailed);
        }
        Ok(Some(may_emit_non_entry))
    }

    fn stage_passage_transitions(
        &mut self,
        next: VehicleState,
        range: ConflictPassageRange,
        limit: usize,
    ) -> Result<bool, StepError> {
        let read = crate::kernel::phase::StepReadView {
            handoff_grants: None,
            binding: self.binding,
            committed: &self.committed,
            derived: &self.derived,
            contender_frontier: None,
            new_vehicle: None,
        };
        let conflict = crate::kernel::conflict::ConflictRead::new(
            &self.committed.conflict,
            &self.derived.conflict,
            &self.workspace.conflict,
        );
        let transitions = &mut self.workspace.conflict_passage_transitions;
        passage_transitions(read, conflict, next, range, |transition| {
            if transitions.len() >= limit {
                return Err(StepError::ConflictInvariantViolation);
            }
            transitions.push(transition);
            Ok(())
        })
    }
}
