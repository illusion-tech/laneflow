#[cfg(test)]
use super::*;
use crate::kernel::tick::WaitingStopError;
use laneflow_static_contract::WaitingZoneOrdinal;

use super::injection::preview_dispatch_fuse_forced;
use super::model::{
    WaitingAdmissionClaim, WaitingDecision, WaitingDecisionOutcome, WaitingMembership,
    WaitingNoGrantReason, WaitingProjectionReason, WaitingRouteAnchor, WaitingStopConstraint,
    WaitingVehiclePlan,
};
use super::preview::{prepare_waiting_previews_dispatched, prepare_waiting_previews_fused};
use super::{
    NON_ENTRY_MAX_PARTS, NON_ENTRY_PARALLEL_ROWS, NonEntryPart, front_at_hop_boundary,
    front_strictly_upstream, next_crossed_waiting, non_entry_gate_anchors, non_entry_gate_outcome,
    post_step_physical_rank, reserve_waiting_exact, waiting_plan_for_preview,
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
        self.workspace.staged_transition_events.clear();
        #[cfg(test)]
        let sparse_clear = crate::kernel::sparse_cost_research::begin(
            0,
            self.workspace.waiting_plan_by_vehicle.len(),
        );
        self.workspace.waiting_plan_by_vehicle.fill(None);
        #[cfg(test)]
        drop(sparse_clear);
        self.workspace
            .waiting_plans
            .reserve(self.derived.active_order.len())?;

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
                if !preview_dispatch_fuse_forced()
                    && super::preview::preview_dispatch_possible(
                        self.derived.active_order.len(),
                    ) =>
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
                    crate::kernel::execution_evidence::fused(
                        matches!(
                            execution,
                            Some(crate::kernel::execution::ExecutionResources::Pool(_))
                        ) && !preview_dispatch_fuse_forced(),
                        self.derived.active_order.len(),
                    ),
                );
                prepare_waiting_previews_fused(self.workspace, view, delta_s, cache_limit)?
            }
        }
        #[cfg(test)]
        let _assembly = preview_stage::begin(preview_stage::ASSEMBLY);
        let previews = &self.workspace.next_states;
        self.workspace
            .waiting_plans
            .collect(previews.len(), execution, |index| {
                let (update_sequence, preview) = previews[index];
                waiting_plan_for_preview(view, update_sequence, preview, delta_s)
            })?;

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
                .profiles
                .get(state.profile)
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
    ) -> Result<Option<WaitingStopConstraint>, WaitingStopError> {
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
        let compiled = self.compiled_route(state.route).ok_or(WaitingStopError)?;
        let stop_index = usize::try_from(stop_hop)
            .ok()
            .and_then(|value| value.checked_add(1))
            .ok_or(WaitingStopError)?;
        let distance = distance_to_occurrence_start(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            state.route_edge_index as usize,
            state.progress_mm,
            stop_index,
        )
        .ok_or(WaitingStopError)?;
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
        finalized: crate::kernel::conflict_tick::FinalizedRows<'_>,
        tick: u64,
        execution: Option<&crate::kernel::execution::ExecutionResources>,
    ) -> Result<(), crate::StepError> {
        let updates = finalized.updates();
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
        // 收尾已完整检查本拍的门范围。仅省去非入口遍历，入口前缀与事件仍按原序处理。
        if finalized.may_emit_non_entry {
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
        }
        self.workspace
            .waiting_staged_decisions
            .sort_unstable_by_key(|decision| {
                (decision.vehicle_update_sequence, decision.anchor.hop)
            });
        self.stage_transition_events(finalized, tick, execution)?;
        Ok(())
    }

    /// 正式资源行已给出更新序号。逐行发现并直接生成，省去锚点表与第二次读车。
    fn visit_non_entry<E>(
        read: crate::kernel::phase::StepReadView<'_>,
        updates: &crate::kernel::motion_updates::MotionUpdates,
        rows: &[crate::kernel::motion_updates::ResourceRow],
        mut emit: impl FnMut(WaitingDecision) -> Result<(), E>,
    ) -> Result<(), E> {
        let lengths = read.binding.revision.traffic().lane_lengths_millimetres();
        for &resource in rows {
            let row = updates.row(resource.index(), &read.committed.vehicles);
            let source = row.source;
            let compiled = read.committed.routes[source.route().index() as usize]
                .compiled
                .as_ref()
                .expect("live route");
            let position = source.position();
            for (maneuver_occurrence_index, hop) in
                non_entry_gate_anchors(compiled, position.route_edge_index, row.position(), lengths)
            {
                // 黄灯困境区豁免仍基于拍初位置与速度。
                let outcome = non_entry_gate_outcome(
                    read,
                    compiled.hop_gate[hop as usize].expect("indexed Gate"),
                    source.profile(),
                    source.speed_mm_s(),
                    crate::kernel::conflict_tick::gate_hop_line_distance(compiled, &position, hop),
                );
                emit(WaitingDecision {
                    vehicle: source.handle(),
                    vehicle_update_sequence: resource.sequence,
                    zone: None,
                    anchor: WaitingRouteAnchor {
                        route: source.route(),
                        maneuver_occurrence_index,
                        hop,
                    },
                    outcome,
                })?;
            }
        }
        Ok(())
    }

    fn stage_non_entry_serial(
        &mut self,
        updates: &crate::kernel::motion_updates::MotionUpdates,
    ) -> Result<(), crate::StepError> {
        let read = crate::kernel::phase::StepReadView {
            handoff_grants: None,
            binding: self.binding,
            committed: &self.committed,
            derived: &self.derived,
            contender_frontier: None,
            new_vehicle: None,
        };
        let out = &mut self.workspace.waiting_staged_decisions;
        let prefix = out.len();
        #[cfg(test)]
        let capacity = out.capacity();
        let mut missing = 0;
        Self::visit_non_entry(read, updates, updates.resource_rows(), |decision| {
            crate::kernel::output_batch::append(out, decision, &mut missing);
            #[cfg(test)]
            NON_ENTRY_GENERATION_VISITS.set(NON_ENTRY_GENERATION_VISITS.get() + 1);
            Ok::<_, crate::StepError>(())
        })?;
        #[cfg(test)]
        if (out.len() > capacity || missing > 0) && waiting_reservation_injected_failure() {
            return Err(crate::StepError::WaitingScratchAllocFailed);
        }
        if missing == 0 {
            return Ok(());
        }
        crate::kernel::output_batch::refill(
            out,
            prefix,
            missing,
            crate::StepError::WaitingScratchAllocFailed,
            crate::StepError::WaitingInvariantViolation,
            |emit| {
                Self::visit_non_entry(read, updates, updates.resource_rows(), |decision| {
                    emit(decision);
                    Ok(())
                })
            },
        )
    }

    /// 段内直接读正式序号，私有暂存不足时尚未拼接，可退回串行。
    fn stage_non_entry_parallel(
        &mut self,
        updates: &crate::kernel::motion_updates::MotionUpdates,
        resources: &crate::kernel::execution::ExecutionResources,
        parts: &mut Vec<NonEntryPart>,
    ) -> Result<bool, crate::StepError> {
        let rows = updates.resource_rows();
        let budget = resources
            .dispatch_threads()
            .saturating_mul(4)
            .clamp(1, NON_ENTRY_MAX_PARTS);
        let span = rows.len().div_ceil(budget).max(1);
        let count = rows.len().div_ceil(span);
        if parts.len() < count {
            if parts.try_reserve(count - parts.len()).is_err() {
                return Ok(false);
            }
            parts.resize_with(count, NonEntryPart::default);
        }
        let read = self.read_view();
        resources.for_each_part(&mut parts[..count], 1, |part, out| {
            let out = &mut out[0];
            out.decisions.clear();
            let start = part * span;
            let end = (start + span).min(rows.len());
            out.alloc_failed =
                Self::visit_non_entry(read, updates, &rows[start..end], |decision| {
                    out.decisions.try_reserve(1)?;
                    out.decisions.push(decision);
                    Ok::<_, std::collections::TryReserveError>(())
                })
                .is_err();
        });
        let parts = &parts[..count];
        let mut total = 0usize;
        for part in parts {
            if part.alloc_failed {
                return Ok(false);
            }
            total = total
                .checked_add(part.decisions.len())
                .ok_or(crate::StepError::WaitingScratchAllocFailed)?;
        }
        let out = &mut self.workspace.waiting_staged_decisions;
        #[cfg(test)]
        if total > out.capacity() - out.len() && waiting_reservation_injected_failure() {
            return Err(crate::StepError::WaitingScratchAllocFailed);
        }
        if !crate::kernel::output_batch::prepare(out, total) {
            return Err(crate::StepError::WaitingScratchAllocFailed);
        }
        for part in parts {
            out.extend_from_slice(&part.decisions);
        }
        #[cfg(test)]
        {
            NON_ENTRY_DISCOVERY_VISITS.set(NON_ENTRY_DISCOVERY_VISITS.get() + rows.len());
            NON_ENTRY_GENERATION_VISITS.set(NON_ENTRY_GENERATION_VISITS.get() + total);
            NON_ENTRY_PARALLEL_VISITS.set(NON_ENTRY_PARALLEL_VISITS.get() + total);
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
