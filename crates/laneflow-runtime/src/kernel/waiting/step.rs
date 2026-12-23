#[cfg(test)]
use super::*;
use laneflow_static_contract::WaitingZoneOrdinal;

use super::injection::preview_dispatch_fuse_forced;
use super::model::{
    WaitingAdmissionClaim, WaitingDecision, WaitingDecisionOutcome, WaitingMembership,
    WaitingNoGrantReason, WaitingProjectionReason, WaitingRouteAnchor, WaitingStopConstraint,
    WaitingVehiclePlan,
};
use super::preview::{
    PREVIEW_MAX_PARTS, PREVIEW_PARALLEL_CONSUME_ROWS, prepare_waiting_previews_dispatched,
    prepare_waiting_previews_fused,
};
use super::{
    NON_ENTRY_MAX_PARTS, NON_ENTRY_PARALLEL_ROWS, NonEntryGateAnchor, NonEntryPart, NonEntryStatus,
    front_at_hop_boundary, front_strictly_upstream, next_crossed_waiting, non_entry_gate_anchors,
    non_entry_gate_outcome, post_step_physical_rank, reserve_waiting_exact,
    waiting_plan_for_preview,
};
use crate::kernel::tables::distance_to_occurrence_start;
use crate::{TrafficTransitionEvent, TrafficTransitionKind};

impl crate::kernel::phase::StepWorkspace<'_> {
    pub(crate) fn prepare_waiting_step(
        &mut self,
        delta_s: f32,
        execution: Option<&crate::kernel::execution::ExecutionResources>,
    ) -> Result<(), crate::StepError> {
        #[cfg(test)]
        let _preamble = preview_stage::begin(preview_stage::PREAMBLE);
        // 完整校验移到入口：账本对得上时已提交的成员行只经由已校验的提交改变。
        if !self.workspace.committed_check.trusted() && !self.waiting_member_rows_valid() {
            return Err(crate::StepError::WaitingInvariantViolation);
        }
        self.workspace.waiting_plans.clear();
        self.workspace.waiting_claims.clear();
        self.workspace.waiting_staged_decisions.clear();
        self.workspace.waiting_non_entry_anchors.clear();
        self.workspace.staged_transition_events.clear();
        #[cfg(test)]
        let sparse_clear = crate::kernel::sparse_cost_research::begin(
            0,
            self.workspace.waiting_plan_by_vehicle.len(),
        );
        self.workspace.waiting_plan_by_vehicle.fill(None);
        #[cfg(test)]
        drop(sparse_clear);
        reserve_waiting_exact(
            &mut self.workspace.waiting_plans,
            self.derived.active_order.len(),
        )?;

        // 同拍缓存按活动车辆顺序保留；非入口 Gate 决策仍使用正式 staged motion。
        // 扩容失败只缩短可复用的前缀，不新增错误，也不改变领域检查的首错。
        self.workspace.clear_motion_cache();
        let _ = self
            .workspace
            .motion_cache
            .try_reserve(self.derived.active_order.len());
        // 备用缓冲与缓存同容量，换入时不再分配；预留失败只是不换入。
        let spare = &mut self.workspace.motion_cache_spare;
        let _ = spare.try_reserve(self.derived.active_order.len().saturating_sub(spare.len()));
        let cache_limit = self.workspace.motion_cache.capacity();
        #[cfg(test)]
        let cache_limit = cache_limit.min(crate::kernel::tick::motion_cache_limit());
        self.workspace.next_states.clear();
        reserve_waiting_exact(
            &mut self.workspace.next_states,
            self.derived.active_order.len(),
        )?;
        // P2 第一遍：独立计算只读共享输入、写独占槽位；motion_cache/next_states
        // 规范写入保持协调器单写者（#705 提取边界）。融合路径在 live 序上流式
        // 逐车交错（身份检查 → Active 过滤 → 预览 → staging），不物化输入表；
        // 分发路径在内部完成输入发现（checked 预留）与路径选择。
        // 与 read_view 相同的字段级只读投影：持有 committed/derived 借用期间
        // 仍可独占 workspace 字段完成规范消费。
        let view = crate::kernel::phase::StepReadView {
            handoff_grants: None,
            binding: self.binding,
            committed: &self.committed,
            derived: &self.derived,
            contender_frontier: None,
            new_vehicle: None,
        };
        #[cfg(test)]
        drop(_preamble);
        match execution {
            Some(resources @ crate::kernel::execution::ExecutionResources::Pool(_))
                if !preview_dispatch_fuse_forced() =>
            {
                prepare_waiting_previews_dispatched(
                    self.workspace,
                    view,
                    resources,
                    delta_s,
                    cache_limit,
                )?;
            }
            _ => {
                #[cfg(test)]
                count_preview_path(|counts| counts.fused += 1);
                #[cfg(feature = "execution-evidence")]
                crate::kernel::execution_evidence::route(
                    crate::kernel::execution_evidence::Phase::WaitingPreview,
                    crate::kernel::execution_evidence::Route::FusedSerialExecutor,
                );
                prepare_waiting_previews_fused(self.workspace, view, delta_s, cache_limit)?
            }
        }
        #[cfg(test)]
        let _assembly = preview_stage::begin(preview_stage::ASSEMBLY);
        // 逐预览求本车 Waiting 计划只读已提交状态与路线；大工作集先分段并行
        // 筛出会产生计划或错误的预览，协调器只对这些按序重算并写入。其余预览
        // 在串行路径上同样直接跳过，首错与计划集合不变（计划随后整体排序）。
        let previews = self.workspace.next_states.len();
        let mut screened = false;
        if previews >= PREVIEW_PARALLEL_CONSUME_ROWS
            && let Some(resources) = execution.filter(|resources| resources.coordinator_parallel())
            && let Some(mut hits) = resources.sparse_indices()
        {
            hits.clear();
            if hits.try_reserve(previews).is_ok() {
                hits.resize(previews, 0);
                let parts = resources
                    .dispatch_threads()
                    .saturating_mul(4)
                    .min(PREVIEW_MAX_PARTS)
                    .min(previews)
                    .max(1);
                let span = previews.div_ceil(parts).max(1);
                // 按段长取整后的实际段数，每段都有输出块。
                let parts = previews.div_ceil(span);
                let next_states = &self.workspace.next_states;
                let found: [usize; PREVIEW_MAX_PARTS] = {
                    let mut work: [(&mut [u32], usize); PREVIEW_MAX_PARTS] =
                        std::array::from_fn(|_| (&mut [][..], 0));
                    for (slot, chunk) in work.iter_mut().zip(hits.chunks_mut(span)) {
                        slot.0 = chunk;
                    }
                    resources.for_each_part(&mut work[..parts], 1, |part, output| {
                        let (hits, found) = &mut output[0];
                        let start = part * span;
                        for (offset, &(update_sequence, preview)) in next_states
                            [start..(start + span).min(previews)]
                            .iter()
                            .enumerate()
                        {
                            if !matches!(
                                waiting_plan_for_preview(view, update_sequence, preview, delta_s),
                                Ok(None)
                            ) {
                                hits[*found] =
                                    u32::try_from(start + offset).expect("preview index fits u32");
                                *found += 1;
                            }
                        }
                    });
                    std::array::from_fn(|part| work[part].1)
                };
                for (part, &found) in found[..parts].iter().enumerate() {
                    for &index in &hits[part * span..part * span + found] {
                        let (update_sequence, preview) = self.workspace.next_states[index as usize];
                        if let Some(plan) =
                            waiting_plan_for_preview(view, update_sequence, preview, delta_s)?
                        {
                            self.workspace.waiting_plans.push(plan);
                        }
                    }
                }
                screened = true;
            }
        }
        if !screened {
            for preview_index in 0..previews {
                let (update_sequence, preview) = self.workspace.next_states[preview_index];
                if let Some(plan) =
                    waiting_plan_for_preview(view, update_sequence, preview, delta_s)?
                {
                    self.workspace.waiting_plans.push(plan);
                }
            }
        }

        self.workspace.waiting_plans.sort_unstable_by_key(|plan| {
            (
                plan.zone.raw(),
                plan.approach_distance_mm,
                plan.vehicle_update_sequence,
                plan.entry_hop,
            )
        });
        let mut staged_zone = None;
        for index in 0..self.workspace.waiting_plans.len() {
            if self.workspace.waiting_plans[index].decision == WaitingDecisionOutcome::NotEvaluated
            {
                continue;
            }
            let plan = self.workspace.waiting_plans[index];
            if staged_zone != Some(plan.zone) {
                self.stage_waiting_zone(plan.zone)?;
                staged_zone = Some(plan.zone);
            }
            let zone_index = plan.zone.index();
            let max_occupancy = self
                .binding
                .revision
                .traffic()
                .relations()
                .waiting_zone(plan.zone)
                .ok_or(crate::StepError::WaitingInvariantViolation)?
                .max_occupancy();
            if self.workspace.waiting_staged_occupancy[zone_index] >= max_occupancy {
                self.workspace.waiting_plans[index].decision =
                    WaitingDecisionOutcome::NoGrant(WaitingNoGrantReason::Capacity);
                continue;
            }
            let state = self
                .vehicle_state(plan.vehicle)
                .ok_or(crate::StepError::WaitingInvariantViolation)?;
            let profile = self
                .binding
                .revision
                .traffic()
                .relations()
                .vehicle_profile(state.profile)
                .ok_or(crate::StepError::WaitingInvariantViolation)?;
            let gap = if self.workspace.waiting_staged_occupancy[zone_index] == 0 {
                0
            } else {
                u64::from(profile.min_gap_mm())
            };
            let required = self.workspace.waiting_staged_storage_mm[zone_index]
                .checked_add(gap)
                .and_then(|value| value.checked_add(u64::from(state.length_mm)))
                .ok_or(crate::StepError::WaitingInvariantViolation)?;
            let storage_length_mm = self
                .compiled_route(state.route)
                .and_then(|compiled| compiled.waiting.get(plan.occurrence_index as usize))
                .map(|occurrence| occurrence.storage_length_mm)
                .ok_or(crate::StepError::WaitingInvariantViolation)?;
            if required > u64::from(storage_length_mm) {
                self.workspace.waiting_plans[index].decision =
                    WaitingDecisionOutcome::NoGrant(WaitingNoGrantReason::PhysicalStorage);
                continue;
            }
            self.workspace.waiting_staged_occupancy[zone_index] =
                self.workspace.waiting_staged_occupancy[zone_index]
                    .checked_add(1)
                    .ok_or(crate::StepError::WaitingInvariantViolation)?;
            self.workspace.waiting_staged_storage_mm[zone_index] = required;
        }

        let grant_count = self
            .workspace
            .waiting_plans
            .iter()
            .filter(|plan| plan.decision == WaitingDecisionOutcome::Granted)
            .count();
        reserve_waiting_exact(&mut self.workspace.waiting_claims, grant_count)?;
        reserve_waiting_exact(
            &mut self.workspace.waiting_staged_decisions,
            self.workspace.waiting_plans.len(),
        )?;
        for index in 0..self.workspace.waiting_plans.len() {
            let mut plan = self.workspace.waiting_plans[index];
            match plan.decision {
                WaitingDecisionOutcome::Granted => {
                    let state = self
                        .vehicle_state(plan.vehicle)
                        .ok_or(crate::StepError::WaitingInvariantViolation)?;
                    let compiled = self
                        .compiled_route(state.route)
                        .ok_or(crate::StepError::WaitingInvariantViolation)?;
                    if let Some(next) = next_crossed_waiting(
                        compiled,
                        plan.occurrence_index,
                        plan.preview_route_edge_index,
                    ) {
                        plan.stop_hop = Some(next.entry_hop);
                        plan.stop_zone = Some(next.zone);
                        plan.stop_maneuver_index = Some(next.maneuver_index);
                        plan.projection = Some(WaitingProjectionReason::EvaluationHorizon);
                    }
                }
                WaitingDecisionOutcome::NoGrant(reason) => {
                    plan.stop_hop = Some(plan.entry_hop);
                    plan.stop_zone = Some(plan.zone);
                    plan.stop_maneuver_index = Some(plan.maneuver_index);
                    plan.projection = Some(match reason {
                        WaitingNoGrantReason::Capacity => WaitingProjectionReason::Capacity,
                        WaitingNoGrantReason::PhysicalStorage => {
                            WaitingProjectionReason::PhysicalStorage
                        }
                        WaitingNoGrantReason::CombinedResource(_) => {
                            unreachable!("local reducer only rejects local resources")
                        }
                    });
                }
                WaitingDecisionOutcome::NotEvaluated | WaitingDecisionOutcome::NotRequired => {}
                WaitingDecisionOutcome::Deferred => {
                    unreachable!("local reducer has no combined outcome")
                }
            }
            self.workspace.waiting_plans[index] = plan;
            self.workspace.waiting_plan_by_vehicle[plan.vehicle.index() as usize] =
                std::num::NonZeroU32::new(
                    u32::try_from(index)
                        .map_err(|_| crate::StepError::WaitingInvariantViolation)?
                        + 1,
                );
        }
        Ok(())
    }

    /// Conflict 单写者取得包含该 Waiting entitlement 的完整 bundle 后，才把本地
    /// zone reducer 的 provisional grant 激活为可随 crossing 提交的 claim。
    pub(crate) fn activate_waiting_claim(
        &mut self,
        vehicle: crate::VehicleHandle,
        entry_hop: u32,
    ) -> Result<(), crate::StepError> {
        let plan = self
            .workspace
            .waiting_plan_by_vehicle
            .get(vehicle.index() as usize)
            .copied()
            .flatten()
            .and_then(|index| {
                self.workspace
                    .waiting_plans
                    .get(index.get() as usize - 1)
                    .copied()
            })
            .filter(|plan| {
                plan.vehicle == vehicle
                    && plan.entry_hop == entry_hop
                    && plan.decision == WaitingDecisionOutcome::Granted
            });
        let Some(plan) = plan else {
            return Ok(());
        };
        let plan_index = self.workspace.waiting_plan_by_vehicle[vehicle.index() as usize]
            .ok_or(crate::StepError::WaitingInvariantViolation)?
            .get()
            - 1;
        reserve_waiting_exact(&mut self.workspace.waiting_claims, 1)?;
        self.workspace.waiting_claims.push(WaitingAdmissionClaim {
            vehicle: plan.vehicle,
            vehicle_update_sequence: plan.vehicle_update_sequence,
            occurrence_index: plan.occurrence_index,
            zone: plan.zone,
            entry_hop: plan.entry_hop,
            release_hop: plan.release_hop,
            approach_distance_mm: plan.approach_distance_mm,
            plan_index,
            post_step_group: 0,
            post_step_rank: 0,
        });
        Ok(())
    }

    /// 只初始化本 tick 实际请求的 zone；失败重试也总是从 committed state 开始。
    pub(crate) fn stage_waiting_zone(
        &mut self,
        zone: WaitingZoneOrdinal,
    ) -> Result<(), crate::StepError> {
        if self.waiting_zone_member_count(zone).is_none() {
            return Err(crate::StepError::WaitingInvariantViolation);
        }
        #[cfg(test)]
        count_waiting_work(|counts| counts.staged_zones += 1);
        let state = self.committed.waiting_zones[zone.index()];
        // R6-2 复审修：拍初已占存储读派生聚合（与队列链同维护，#1272 评审
        // 要求 P4 staged 从同一拍初聚合初始化再叠加本拍准入）；聚合缺行
        // 或异常哨兵按拍初不变量违例上抛，不再逐成员重扫。
        let Some(&used) = self.derived.waiting_occupied_storage_mm.get(zone.index()) else {
            return Err(crate::StepError::WaitingInvariantViolation);
        };
        if used == u64::MAX {
            return Err(crate::StepError::WaitingInvariantViolation);
        }
        self.workspace.waiting_next_counters[zone.index()] = state.next_admission_sequence;
        self.workspace.waiting_staged_occupancy[zone.index()] = state.occupancy;
        self.workspace.waiting_staged_storage_mm[zone.index()] = used;
        Ok(())
    }

    pub(crate) fn waiting_stop_for(
        &self,
        state: &crate::VehicleState,
    ) -> Result<Option<WaitingStopConstraint>, crate::StepError> {
        let Some(plan) = self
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
            })
            .filter(|plan| plan.vehicle == state.handle)
        else {
            return Ok(None);
        };
        let Some(stop_hop) = plan.stop_hop else {
            return Ok(None);
        };
        let compiled = self
            .compiled_route(state.route)
            .ok_or(crate::StepError::WaitingInvariantViolation)?;
        let stop_index = usize::try_from(stop_hop)
            .ok()
            .and_then(|value| value.checked_add(1))
            .ok_or(crate::StepError::WaitingInvariantViolation)?;
        let distance = distance_to_occurrence_start(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            state.route_edge_index as usize,
            state.progress_mm,
            stop_index,
        )
        .ok_or(crate::StepError::WaitingInvariantViolation)?;
        Ok(Some(WaitingStopConstraint {
            distance,
            hop: stop_hop,
        }))
    }

    pub(crate) fn finalize_waiting_step(
        &mut self,
        updates: &mut crate::kernel::motion_updates::MotionUpdates,
    ) -> Result<(), crate::StepError> {
        self.workspace.next_state_by_vehicle.fill(0);
        for (update_index, slot) in updates.slot_indices().enumerate() {
            let encoded = u32::try_from(update_index)
                .ok()
                .and_then(|value| value.checked_add(1))
                .ok_or(crate::StepError::WaitingInvariantViolation)?;
            self.workspace.next_state_by_vehicle[slot] = encoded;
        }

        // 先 stage tick-start membership 的 successful release。
        for update_index in 0..updates.len() {
            let slot = updates.slot_index(update_index);
            let old = self
                .committed
                .vehicles
                .active_control(slot)
                .ok_or(crate::StepError::WaitingInvariantViolation)?;
            if let Some(membership) = old.waiting
                && updates.staged_route_cursor(update_index) > membership.release_hop
            {
                let (_, next) = updates.get(update_index, &self.committed.vehicles);
                updates.set_control(
                    update_index,
                    next.status,
                    next.maneuver_traversal,
                    None,
                    &self.committed.vehicles,
                )?;
            }
        }

        // successful entry 才消耗 admission sequence；同拍 entry+release 仍消耗 counter。
        // 先从 staged motion 计算物理 rank，再按 zone 内 post-step front-to-back 分配。
        for claim_index in 0..self.workspace.waiting_claims.len() {
            let mut claim = self.workspace.waiting_claims[claim_index];
            let encoded = self.workspace.next_state_by_vehicle[claim.vehicle.index() as usize];
            let update_index = encoded
                .checked_sub(1)
                .map(|value| value as usize)
                .ok_or(crate::StepError::WaitingInvariantViolation)?;
            let next = updates.get(update_index, &self.committed.vehicles).1;
            if next.route_edge_index <= claim.entry_hop {
                claim.post_step_group = u8::MAX;
                self.workspace.waiting_claims[claim_index] = claim;
                continue;
            }
            let (group, rank) = post_step_physical_rank(
                self.compiled_route(next.route)
                    .ok_or(crate::StepError::WaitingInvariantViolation)?,
                &next,
                claim.release_hop,
            )
            .ok_or(crate::StepError::WaitingInvariantViolation)?;
            claim.post_step_group = group;
            claim.post_step_rank = rank;
            self.workspace.waiting_claims[claim_index] = claim;
        }
        self.workspace
            .waiting_claims
            .retain(|claim| claim.post_step_group != u8::MAX);
        self.workspace.waiting_claims.sort_unstable_by_key(|claim| {
            (
                claim.zone.raw(),
                claim.post_step_group,
                claim.post_step_rank,
                claim.vehicle_update_sequence,
                claim.entry_hop,
            )
        });
        for claim in self.workspace.waiting_claims.iter().copied() {
            let plan_index = claim.plan_index as usize;
            let mut plan = self.workspace.waiting_plans[plan_index];
            let encoded = self.workspace.next_state_by_vehicle[claim.vehicle.index() as usize];
            let update_index = encoded
                .checked_sub(1)
                .map(|value| value as usize)
                .ok_or(crate::StepError::WaitingInvariantViolation)?;
            let (_, mut next) = updates.get(update_index, &self.committed.vehicles);
            let zone_index = claim.zone.index();
            let sequence = self.workspace.waiting_next_counters[zone_index];
            self.workspace.waiting_next_counters[zone_index] = sequence
                .checked_add(1)
                .ok_or(crate::StepError::WaitingAdmissionSequenceExhausted)?;
            plan.admission_sequence = Some(sequence);
            if next.route_edge_index <= claim.release_hop {
                next.waiting_membership = Some(WaitingMembership {
                    waiting_zone: claim.zone,
                    admission_sequence: sequence,
                    release_hop: claim.release_hop,
                });
            } else {
                next.waiting_membership = None;
            }
            updates.set_control(
                update_index,
                next.status,
                next.maneuver_traversal,
                next.waiting_membership,
                &self.committed.vehicles,
            )?;
            self.workspace.waiting_plans[plan_index] = plan;
        }

        Ok(())
    }

    pub(crate) fn finalize_waiting_outputs(
        &mut self,
        updates: &crate::kernel::motion_updates::MotionUpdates,
        tick: u64,
        execution: Option<&crate::kernel::execution::ExecutionResources>,
    ) -> Result<(), crate::StepError> {
        for plan in self.workspace.waiting_plans.iter().copied() {
            self.workspace
                .waiting_staged_decisions
                .push(WaitingDecision {
                    vehicle: plan.vehicle,
                    vehicle_update_sequence: plan.vehicle_update_sequence,
                    zone: Some(plan.zone),
                    anchor: WaitingRouteAnchor {
                        route: self
                            .vehicle_state(plan.vehicle)
                            .ok_or(crate::StepError::WaitingInvariantViolation)?
                            .route,
                        maneuver_occurrence_index: plan.maneuver_index,
                        hop: plan.entry_hop,
                    },
                    outcome: self.final_waiting_decision(plan),
                });
        }
        let parallel = execution.filter(|resources| {
            resources.coordinator_parallel()
                && updates.resource_rows().len() >= NON_ENTRY_PARALLEL_ROWS
        });
        let staged = match parallel
            .and_then(|resources| resources.non_entry_parts().map(|parts| (resources, parts)))
        {
            Some((resources, mut parts)) => {
                self.stage_non_entry_parallel(updates, resources, &mut parts)?
            }
            None => false,
        };
        if !staged {
            self.stage_non_entry_serial(updates)?;
        }
        self.workspace.waiting_non_entry_anchors.clear();
        self.workspace
            .waiting_staged_decisions
            .sort_unstable_by_key(|decision| {
                (decision.vehicle_update_sequence, decision.anchor.hop)
            });
        self.stage_transition_events(updates, tick, execution)?;
        Ok(())
    }

    /// 逐行发现非入口 Gate 锚点，再按 live 序号生成决定。
    fn stage_non_entry_serial(
        &mut self,
        updates: &crate::kernel::motion_updates::MotionUpdates,
    ) -> Result<(), crate::StepError> {
        self.workspace.waiting_non_entry_anchors.clear();
        for &update_index in updates.resource_rows() {
            let row = updates.row(update_index, &self.committed.vehicles);
            let compiled = self.committed.routes[row.source.route().index() as usize]
                .compiled
                .as_ref()
                .expect("live route");
            for (maneuver_occurrence_index, hop) in non_entry_gate_anchors(
                compiled,
                row.source.position().route_edge_index,
                row.position(),
                self.binding.revision.traffic().lane_lengths_millimetres(),
            ) {
                let anchors = &mut self.workspace.waiting_non_entry_anchors;
                if anchors.len() == anchors.capacity() {
                    #[cfg(test)]
                    if waiting_reservation_injected_failure() {
                        return Err(crate::StepError::WaitingScratchAllocFailed);
                    }
                    // 按已发现的行摊还增长，不按全路线或车辆容量预留。
                    anchors
                        .try_reserve(1)
                        .map_err(|_| crate::StepError::WaitingScratchAllocFailed)?;
                }
                anchors.push(NonEntryGateAnchor {
                    update_index,
                    maneuver_occurrence_index,
                    hop,
                });
            }
        }
        reserve_waiting_exact(
            &mut self.workspace.waiting_staged_decisions,
            self.workspace.waiting_non_entry_anchors.len(),
        )?;
        let mut live_cursor = 0;
        let mut previous_update = None;
        let mut vehicle_update_sequence = 0;
        for index in 0..self.workspace.waiting_non_entry_anchors.len() {
            #[cfg(test)]
            NON_ENTRY_GENERATION_VISITS.set(NON_ENTRY_GENERATION_VISITS.get() + 1);
            let anchor = self.workspace.waiting_non_entry_anchors[index];
            let old = self
                .committed
                .vehicles
                .slot(updates.slot_index(anchor.update_index))
                .state
                .expect("staged live vehicle");
            if previous_update != Some(anchor.update_index) {
                let sequence = self
                    .workspace
                    .motion_cache
                    .get(anchor.update_index)
                    .filter(|entry| entry.vehicle == old.handle)
                    .map(|entry| entry.update_sequence);
                let sequence = if let Some(sequence) = sequence {
                    live_cursor = sequence;
                    sequence
                } else {
                    // 可选运动缓存可能仅保留前缀；缺失时仍从正式 live 顺序线性合并。
                    loop {
                        #[cfg(test)]
                        NON_ENTRY_SEQUENCE_VISITS.set(NON_ENTRY_SEQUENCE_VISITS.get() + 1);
                        match self.committed.live_order.get(live_cursor) {
                            Some(vehicle) if *vehicle == old.handle => break live_cursor,
                            Some(_) => live_cursor += 1,
                            None => return Err(crate::StepError::WaitingInvariantViolation),
                        }
                    }
                };
                vehicle_update_sequence = u32::try_from(sequence)
                    .map_err(|_| crate::StepError::WaitingInvariantViolation)?;
                previous_update = Some(anchor.update_index);
            }
            let compiled = self.committed.routes[old.route.index() as usize]
                .compiled
                .as_ref()
                .expect("live route");
            let gate = compiled.hop_gate[anchor.hop as usize].expect("indexed Gate");
            // F5 复审修：finalize 消费拍初有效决定（黄灯困境区豁免的门
            // 发布 NotRequired），与 Conflict 发布同源；灯色仍取本 tick
            // 起始，发布后的信号刷新不改写历史决定。
            let position = crate::kernel::vehicle_store::MotionPosition::from(&old);
            let outcome = non_entry_gate_outcome(
                self.read_view(),
                gate,
                old.profile,
                old.speed_mm_s,
                crate::kernel::conflict_tick::gate_hop_line_distance(
                    compiled, &position, anchor.hop,
                ),
            );
            self.workspace
                .waiting_staged_decisions
                .push(WaitingDecision {
                    vehicle: old.handle,
                    vehicle_update_sequence,
                    zone: None,
                    anchor: WaitingRouteAnchor {
                        route: old.route,
                        maneuver_occurrence_index: anchor.maneuver_occurrence_index,
                        hop: anchor.hop,
                    },
                    outcome,
                });
        }
        Ok(())
    }

    /// 按行分段并行生成非入口决定，join 后按段序拼接；段序即行序，拼接结果
    /// 与串行生成相同。序号只取本拍运动缓存，任一行缺缓存时不写任何输出并
    /// 返回 `false`，由串行路径从 live 顺序线性合并。
    fn stage_non_entry_parallel(
        &mut self,
        updates: &crate::kernel::motion_updates::MotionUpdates,
        resources: &crate::kernel::execution::ExecutionResources,
        parts: &mut Vec<NonEntryPart>,
    ) -> Result<bool, crate::StepError> {
        let rows = updates.resource_rows();
        let count = resources
            .dispatch_threads()
            .saturating_mul(4)
            .min(NON_ENTRY_MAX_PARTS)
            .min(rows.len())
            .max(1);
        let span = rows.len().div_ceil(count).max(1);
        if parts.len() < count {
            parts
                .try_reserve(count - parts.len())
                .map_err(|_| crate::StepError::WaitingScratchAllocFailed)?;
            parts.resize_with(count, NonEntryPart::default);
        }
        let read = self.read_view();
        let motion_cache = &self.workspace.motion_cache;
        let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
        resources.for_each_part(&mut parts[..count], 1, |part, out| {
            let out = &mut out[0];
            out.decisions.clear();
            out.status = NonEntryStatus::Complete;
            let start = (part * span).min(rows.len());
            let end = (start + span).min(rows.len());
            for &update_index in &rows[start..end] {
                let row = updates.row(update_index, &read.committed.vehicles);
                let compiled = read.committed.routes[row.source.route().index() as usize]
                    .compiled
                    .as_ref()
                    .expect("live route");
                let mut sequence = None;
                for (maneuver_occurrence_index, hop) in non_entry_gate_anchors(
                    compiled,
                    row.source.position().route_edge_index,
                    row.position(),
                    lengths,
                ) {
                    let old = read
                        .committed
                        .vehicles
                        .slot(updates.slot_index(update_index))
                        .state
                        .expect("staged live vehicle");
                    let vehicle_update_sequence = match sequence {
                        Some(sequence) => sequence,
                        None => {
                            let Some(cached) = motion_cache
                                .get(update_index)
                                .filter(|entry| entry.vehicle == old.handle)
                                .and_then(|entry| u32::try_from(entry.update_sequence).ok())
                            else {
                                out.status = NonEntryStatus::CacheMiss;
                                return;
                            };
                            *sequence.insert(cached)
                        }
                    };
                    let compiled = read.committed.routes[old.route.index() as usize]
                        .compiled
                        .as_ref()
                        .expect("live route");
                    let gate = compiled.hop_gate[hop as usize].expect("indexed Gate");
                    // F5 复审修：同串行路径，消费拍初有效决定（黄灯困境区豁免
                    // 的门发布 NotRequired）；灯色仍取本 tick 起始。
                    let position = crate::kernel::vehicle_store::MotionPosition::from(&old);
                    let outcome = non_entry_gate_outcome(
                        read,
                        gate,
                        old.profile,
                        old.speed_mm_s,
                        crate::kernel::conflict_tick::gate_hop_line_distance(
                            compiled, &position, hop,
                        ),
                    );
                    if out.decisions.try_reserve(1).is_err() {
                        out.status = NonEntryStatus::AllocFailed;
                        return;
                    }
                    out.decisions.push(WaitingDecision {
                        vehicle: old.handle,
                        vehicle_update_sequence,
                        zone: None,
                        anchor: WaitingRouteAnchor {
                            route: old.route,
                            maneuver_occurrence_index,
                            hop,
                        },
                        outcome,
                    });
                }
            }
        });
        let parts = &parts[..count];
        if parts
            .iter()
            .any(|part| part.status == NonEntryStatus::CacheMiss)
        {
            return Ok(false);
        }
        if parts
            .iter()
            .any(|part| part.status == NonEntryStatus::AllocFailed)
        {
            return Err(crate::StepError::WaitingScratchAllocFailed);
        }
        let total = parts.iter().map(|part| part.decisions.len()).sum();
        reserve_waiting_exact(&mut self.workspace.waiting_staged_decisions, total)?;
        for part in parts {
            self.workspace
                .waiting_staged_decisions
                .extend_from_slice(&part.decisions);
        }
        #[cfg(test)]
        {
            NON_ENTRY_DISCOVERY_VISITS.set(NON_ENTRY_DISCOVERY_VISITS.get() + rows.len());
            NON_ENTRY_GENERATION_VISITS.set(NON_ENTRY_GENERATION_VISITS.get() + total);
        }
        Ok(true)
    }

    pub(crate) fn final_waiting_decision(
        &self,
        plan: WaitingVehiclePlan,
    ) -> WaitingDecisionOutcome {
        if plan.decision != WaitingDecisionOutcome::Granted {
            return plan.decision;
        }
        let Some(motion) = self.workspace.conflict_motion_by_vehicle[plan.vehicle.index() as usize]
            .filter(|motion| motion.gate_hop == plan.entry_hop)
        else {
            return WaitingDecisionOutcome::Deferred;
        };
        match motion.outcome {
            crate::ConflictDecisionOutcome::Granted => WaitingDecisionOutcome::Granted,
            crate::ConflictDecisionOutcome::NoGrant(reason) => {
                WaitingDecisionOutcome::NoGrant(WaitingNoGrantReason::CombinedResource(reason))
            }
            crate::ConflictDecisionOutcome::NotEvaluated => WaitingDecisionOutcome::NotEvaluated,
            crate::ConflictDecisionOutcome::NotRequired => WaitingDecisionOutcome::NotRequired,
        }
    }

    pub(crate) fn rollback_waiting_step(&mut self) {
        self.workspace.waiting_dependencies.abort();
        for claim in &self.workspace.waiting_claims {
            let zone_index = claim.zone.index();
            self.workspace.waiting_next_counters[zone_index] =
                self.committed.waiting_zones[zone_index].next_admission_sequence;
        }
        self.workspace.waiting_claims.clear();
        self.workspace.waiting_plans.clear();
        self.workspace.waiting_non_entry_anchors.clear();
        self.workspace.waiting_staged_decisions.clear();
        self.workspace.staged_transition_events.clear();
        #[cfg(test)]
        let sparse_clear = crate::kernel::sparse_cost_research::begin(
            0,
            self.workspace.waiting_plan_by_vehicle.len(),
        );
        self.workspace.waiting_plan_by_vehicle.fill(None);
        #[cfg(test)]
        drop(sparse_clear);
    }

    pub(crate) fn visit_waiting_events(
        &self,
        old: crate::VehicleState,
        next: crate::VehicleState,
        tick: u64,
        update_sequence: u32,
        mut push_event: impl FnMut(TrafficTransitionEvent),
    ) {
        let plan = self
            .workspace
            .waiting_plan_by_vehicle
            .get(old.handle.index() as usize)
            .copied()
            .flatten()
            .and_then(|index| {
                self.workspace
                    .waiting_plans
                    .get(index.get() as usize - 1)
                    .copied()
            })
            .filter(|plan| plan.vehicle == old.handle);
        if let Some(plan) = plan
            && let (Some(reason), Some(stop_hop), Some(zone), Some(maneuver_index)) = (
                plan.projection,
                plan.stop_hop,
                plan.stop_zone,
                plan.stop_maneuver_index,
            )
            && front_strictly_upstream(
                self.compiled_route(old.route).expect("live route"),
                &old,
                stop_hop,
                self.binding.revision.traffic().lane_lengths_millimetres(),
            )
            && front_at_hop_boundary(
                self.compiled_route(next.route).expect("live route"),
                &next,
                stop_hop,
                self.binding.revision.traffic().lane_lengths_millimetres(),
            )
        {
            push_event(TrafficTransitionEvent {
                tick,
                vehicle: old.handle,
                vehicle_update_sequence: update_sequence,
                anchor: crate::TrafficTransitionAnchor::at_gate(WaitingRouteAnchor {
                    route: old.route,
                    maneuver_occurrence_index: maneuver_index,
                    hop: stop_hop,
                }),
                kind: TrafficTransitionKind::ProjectionApplied { zone, reason },
            });
        }
        if let Some(membership) = old.waiting_membership
            && next.route_edge_index > membership.release_hop
        {
            let maneuver_index = old
                .maneuver_traversal
                .map_or(0, |traversal| traversal.maneuver_occurrence_index);
            push_event(TrafficTransitionEvent {
                tick,
                vehicle: old.handle,
                vehicle_update_sequence: update_sequence,
                anchor: crate::TrafficTransitionAnchor::at_gate(WaitingRouteAnchor {
                    route: old.route,
                    maneuver_occurrence_index: maneuver_index,
                    hop: membership.release_hop,
                }),
                kind: TrafficTransitionKind::WaitingLeft {
                    zone: membership.waiting_zone,
                    admission_sequence: membership.admission_sequence,
                },
            });
        }
        if let Some(plan) = plan
            && let Some(sequence) = plan.admission_sequence
        {
            push_event(TrafficTransitionEvent {
                tick,
                vehicle: old.handle,
                vehicle_update_sequence: update_sequence,
                anchor: crate::TrafficTransitionAnchor::at_gate(WaitingRouteAnchor {
                    route: old.route,
                    maneuver_occurrence_index: plan.maneuver_index,
                    hop: plan.entry_hop,
                }),
                kind: TrafficTransitionKind::WaitingEntered {
                    zone: plan.zone,
                    admission_sequence: sequence,
                },
            });
            if next.route_edge_index > plan.release_hop {
                push_event(TrafficTransitionEvent {
                    tick,
                    vehicle: old.handle,
                    vehicle_update_sequence: update_sequence,
                    anchor: crate::TrafficTransitionAnchor::at_gate(WaitingRouteAnchor {
                        route: old.route,
                        maneuver_occurrence_index: plan.maneuver_index,
                        hop: plan.release_hop,
                    }),
                    kind: TrafficTransitionKind::WaitingLeft {
                        zone: plan.zone,
                        admission_sequence: sequence,
                    },
                });
            }
        }
    }

    /// 稳态从已有 member batch 定位非空 zone，而非遍历静态表。队列和语义仍交叉
    /// 验证；未涉及的空 zone 保留历史 counter，由 restore/cutover 做全量验证。
    pub(crate) fn waiting_member_rows_valid(&self) -> bool {
        self.read_view().waiting_member_rows_valid()
    }

    /// 验证一个实际涉及的 zone；全量冷路径和稀疏热路径共享同一队列合同。
    pub(crate) fn waiting_zone_member_count(&self, zone: WaitingZoneOrdinal) -> Option<usize> {
        self.read_view().waiting_zone_member_count(zone)
    }
}
