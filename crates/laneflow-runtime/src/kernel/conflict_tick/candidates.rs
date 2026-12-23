use super::consume::ConsumeStat;
use super::decision::{
    ConflictCandidate, ConflictDecisionOutcome, EvaluatedGate, cached_gate_may_be_reached,
    sort_conflict_candidates,
};
use super::injection::conflict_dispatch_fuse_forced;
use super::schedule::{CONSUME_MAX_PARTS, ConflictMotionPlan};
use super::task_view::{
    CONFLICT_DISPATCH_MIN_ACTIVE, CONFLICT_PARALLEL_DISCOVERY_ROWS, CandidateReport,
    CandidateScratch, ConflictTaskView, DownstreamEvalError, OccurrenceFieldSink,
    SequencedVehicleState, discover_conflict_inputs_parallel,
};
#[cfg(test)]
use super::*;
use super::{map_acquire_error, reserve};
use crate::kernel::conflict::{ConflictAcquireError, ConflictCandidateOrderKey};
use crate::{
    ConflictEligibilityState, ConflictPassageRange, ConflictResourceNoGrant, DownstreamRoutePoint,
    StepError, VehicleState, VehicleStatus,
};

impl crate::kernel::phase::StepWorkspace<'_> {
    /// 计算车辆因未授权 Conflict/Waiting 资源而必须停车的最近约束。
    /// 生产路径经 MotionTaskView::conflict_stop_for（冻结暂存视图）读取；
    /// StepWorkspace 版仅服务既有测试调用。
    #[cfg(test)]
    pub(crate) fn conflict_stop_for(
        &self,
        state: &VehicleState,
    ) -> Result<Option<crate::kernel::tick::ResourceBarrier>, StepError> {
        let grant_hop = self
            .workspace
            .conflict_motion_by_vehicle
            .get(state.handle.index() as usize)
            .copied()
            .flatten()
            .filter(|plan| plan.outcome == ConflictDecisionOutcome::Granted)
            .map(|plan| plan.gate_hop);
        let compiled = self
            .compiled_route(state.route)
            .ok_or(StepError::ConflictInvariantViolation)?;
        let owned_hop = self
            .conflict_read()
            .reservation(state.handle)
            .map(|reservation| reservation.passage_range().admission_gate_hop());
        let first_hop = if state.progress_mm == 0 && state.carry_um == 0 {
            state.route_edge_index.saturating_sub(1)
        } else {
            state.route_edge_index
        };
        let held_waiting_hop = state.waiting_membership.and_then(|member| {
            let index = compiled.waiting.partition_point({
                #[cfg(test)]
                crate::kernel::route_query_research::note_search("conflict_tick:641");
                |entry| entry.release_hop < member.release_hop
            });
            compiled
                .waiting
                .get(index)
                .filter(|entry| {
                    entry.release_hop == member.release_hop && entry.zone == member.waiting_zone
                })
                .map(|entry| entry.entry_hop)
        });
        let authorized = |hop| [grant_hop, owned_hop, held_waiting_hop].contains(&Some(hop));
        // 直接查询有序资源出现记录，不扫描不需要资源的普通 Gate。
        // 同一 admission Gate 的多个 passage 用 partition_point 整段跳过。
        let mut minimum = first_hop;
        let conflict = loop {
            let index = compiled.conflicts.partition_point({
                #[cfg(test)]
                crate::kernel::route_query_research::note_search("conflict_tick:657");
                |entry| entry.admission_hop < minimum
            });
            let Some(entry) = compiled.conflicts.get(index) else {
                break None;
            };
            if !authorized(entry.admission_hop) {
                break Some(entry.admission_hop);
            }
            minimum = entry
                .admission_hop
                .checked_add(1)
                .ok_or(StepError::ConflictInvariantViolation)?;
        };
        let waiting = compiled.waiting.partition_point({
            #[cfg(test)]
            crate::kernel::route_query_research::note_search("conflict_tick:671");
            |entry| entry.entry_hop < first_hop
        });
        let waiting = compiled.waiting[waiting..]
            .iter()
            .find(|entry| !authorized(entry.entry_hop))
            .map(|entry| entry.entry_hop);
        // 申请资格不能决定运动屏障。既有裁决权和本拍 grant 只授权各自的 Gate。
        let Some(hop) = conflict.into_iter().chain(waiting).min() else {
            return Ok(None);
        };
        let distance = crate::kernel::tables::distance_to_occurrence_start(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            state.route_edge_index as usize,
            state.progress_mm,
            hop as usize + 1,
        )
        .ok_or(StepError::ConflictInvariantViolation)?;
        // 旧精确查询不带占用事实分类；按「已知阻塞」语义服务既有停止
        // 行为测试（生产分类走 MotionTaskView::conflict_stop_at）。
        Ok(Some(crate::kernel::tick::ResourceBarrier {
            constraint: crate::kernel::waiting::WaitingStopConstraint { distance, hop },
            stop: Some(crate::kernel::waiting::WaitingStopConstraint { distance, hop }),
        }))
    }

    /// 执行本拍 Conflict 准备：候选求值后接组合仲裁。
    pub(crate) fn prepare_conflict_step(
        &mut self,
        delta_s: f32,
        tick: u64,
        execution: Option<&crate::kernel::execution::ExecutionResources>,
    ) -> Result<(), StepError> {
        self.prepare_conflict_candidates(delta_s, tick, execution)?;
        self.acquire_conflict_candidates_with(tick, execution)
    }

    /// 清空暂存、重建求值前沿，并求值全部活动车辆的 Gate 候选。
    pub(crate) fn prepare_conflict_candidates(
        &mut self,
        delta_s: f32,
        tick: u64,
        execution: Option<&crate::kernel::execution::ExecutionResources>,
    ) -> Result<(), StepError> {
        self.committed
            .prepare_conflict(&mut self.derived, &mut self.workspace.conflict)
            .discard_staged();
        self.committed
            .prepare_conflict(&mut self.derived, &mut self.workspace.conflict)
            .clear_approach_frontier();
        self.workspace.conflict_candidates.clear();
        self.workspace.conflict_candidate_cells.clear();
        self.workspace.conflict_candidate_downstream.clear();
        self.workspace.conflict_grants.clear();
        self.workspace.conflict_passage_transitions.clear();
        self.workspace.conflict_staged_decisions.clear();
        #[cfg(test)]
        let sparse_clear = crate::kernel::sparse_cost_research::begin(
            1,
            self.workspace.conflict_motion_by_vehicle.len()
                + self.workspace.conflict_next_eligibility.len(),
        );
        // 账本完整时只清上拍记下的候选车位；否则整表清空。
        let writes = &mut self.workspace.conflict_table_writes;
        let motion_sparse = writes
            .motion
            .clear_noted(&mut self.workspace.conflict_motion_by_vehicle);
        let next_sparse = writes
            .next
            .clear_noted(&mut self.workspace.conflict_next_eligibility);
        if let Some(resources) = execution.filter(|resources| resources.coordinator_parallel()) {
            // 两张逐车位表各 vehicle_capacity 项，按连续段并行清空，一次池提交。
            let motion = &mut self.workspace.conflict_motion_by_vehicle;
            let eligibility = &mut self.workspace.conflict_next_eligibility;
            let chunk = motion
                .len()
                .max(eligibility.len())
                .div_ceil(resources.dispatch_threads().saturating_mul(4))
                .max(1);
            if !(motion_sparse && next_sparse) {
                resources.install(|| {
                    if !motion_sparse {
                        resources.for_each_part(motion, chunk, |_, part| part.fill(None));
                    }
                    if !next_sparse {
                        resources.for_each_part(eligibility, chunk, |_, part| part.fill(None));
                    }
                });
            }
        } else {
            if !motion_sparse {
                #[cfg(test)]
                let _clear = crate::kernel::eligibility_commit_research::begin(
                    0,
                    self.workspace.conflict_motion_by_vehicle.len(),
                );
                self.workspace.conflict_motion_by_vehicle.fill(None);
            }
            if !next_sparse {
                #[cfg(test)]
                let _clear = crate::kernel::eligibility_commit_research::begin(
                    1,
                    self.workspace.conflict_next_eligibility.len(),
                );
                self.workspace.conflict_next_eligibility.fill(None);
            }
        }
        // 稀疏清空的正确性由全部测试构建逐拍核对：两张表此时必须全空。
        #[cfg(test)]
        assert!(
            self.workspace
                .conflict_motion_by_vehicle
                .iter()
                .all(Option::is_none)
                && self
                    .workspace
                    .conflict_next_eligibility
                    .iter()
                    .all(Option::is_none),
            "sparse clear left a stale conflict slot"
        );
        let active = self.derived.active_order.len();
        let writes = &mut self.workspace.conflict_table_writes;
        writes.motion.restart(active);
        writes.next.restart(active);
        #[cfg(test)]
        drop(sparse_clear);

        self.rebuild_conflict_frontier(execution)?;
        reserve(
            &mut self.workspace.conflict_candidates,
            self.derived.active_order.len(),
        )?;
        reserve(
            &mut self.workspace.conflict_staged_decisions,
            self.derived.active_order.len(),
        )?;

        // #706 增量 D：Pool 执行器下走 P3 真实分发（阈值/强制 + 发现、槽位
        // 预留失败回退）；Caller/无执行器保持融合循环。分发或回退后共享
        // 尾部 reserve + sort；两条路径使用同一保守 Gate 筛选。增量 E：fuse 旋钮
        // （组合矩阵融合侧）优先于 force 与 Pool 执行器。
        let mut dispatched = false;
        if !conflict_dispatch_fuse_forced()
            && let Some(resources @ crate::kernel::execution::ExecutionResources::Pool(_)) =
                execution
        {
            dispatched = self.prepare_conflict_candidates_dispatched(resources, delta_s, tick)?;
        } else {
            #[cfg(test)]
            count_conflict_path(|counts| counts.fused += 1);
            #[cfg(feature = "execution-evidence")]
            crate::kernel::execution_evidence::route(
                crate::kernel::execution_evidence::Phase::ConflictCandidates,
                crate::kernel::execution_evidence::Route::FusedSerialExecutor,
            );
        }
        if !dispatched {
            // 与分发发现序同序的非有限注入计数（cfg(test)，融合参考路径同样
            // 按 live×gate 发现位点火；生产构建零开销）。
            #[cfg(test)]
            let mut workload_index = 0_usize;
            let mut active_index = 0;
            for sequence in 0..self.committed.live_order.len() {
                let vehicle = self.committed.live_order[sequence];
                let Some(state) = self.vehicle_state(vehicle) else {
                    continue;
                };
                if state.status != VehicleStatus::Active {
                    continue;
                }
                let cache_index = active_index;
                active_index += 1;
                if self.conflict_read().reservation(vehicle).is_some() {
                    continue;
                }
                if !cached_gate_may_be_reached(
                    self.read_view(),
                    &self.workspace.motion_cache,
                    &state,
                    sequence,
                    cache_index,
                    delta_s,
                ) {
                    continue;
                }
                #[cfg(test)]
                {
                    if conflict_injection::nonfinite_injected(self.binding.world_id, workload_index)
                    {
                        return Err(StepError::NonFiniteMotion);
                    }
                    workload_index += 1;
                }
                self.evaluate_vehicle_gates(
                    state,
                    u32::try_from(sequence).map_err(|_| StepError::ConflictInvariantViolation)?,
                    cache_index,
                    delta_s,
                    tick,
                )?;
            }
        }

        reserve(
            &mut self.workspace.conflict_staged_decisions,
            self.workspace.conflict_candidates.len(),
        )?;
        #[cfg(test)]
        let sparse_sort =
            crate::kernel::sparse_cost_research::begin(2, self.workspace.conflict_candidates.len());
        sort_conflict_candidates(
            &mut self.workspace.conflict_candidates,
            &mut self.workspace.conflict_candidate_order,
        );
        #[cfg(test)]
        drop(sparse_sort);
        Ok(())
    }

    /// P3 分发路径（D3/D5）：输入发现（镜像串行循环的跳过语义与
    /// cache_index 递增次序）→ 阈值/强制 → 槽位 → 块分发 → 完整 join →
    /// 协调器按 live×gate 发现序规范消费（共享写与真实预留原位施加）。
    /// 空工作集由协调器直接完成；返回 Ok(false) 表示回退融合；发现/槽位
    /// 预留失败与任务局部暂存不足都不新增领域错误。
    pub(super) fn prepare_conflict_candidates_dispatched(
        &mut self,
        execution: &crate::kernel::execution::ExecutionResources,
        delta_s: f32,
        tick: u64,
    ) -> Result<bool, StepError> {
        let view = ConflictTaskView {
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
            waiting_plans: &self.workspace.waiting_plans,
            waiting_plan_by_vehicle: &self.workspace.waiting_plan_by_vehicle,
            motion_cache: &self.workspace.motion_cache,
            motion_previews: &self.workspace.motion_previews,
        };
        let inputs = &mut self.workspace.conflict_inputs;
        inputs.clear();
        #[cfg(test)]
        let input_injected = conflict_injection::input_reserve_injected(self.binding.world_id);
        #[cfg(not(test))]
        let input_injected = false;
        // Active 数是筛选工作集的上界，无须再扫描一遍 live_order 预数；
        // Completed 留存不扩大预留，实际不足时仍回退同一融合求值。
        let projected = view.read.derived.active_order.len();
        if inputs.try_reserve(projected).is_err() || input_injected {
            #[cfg(test)]
            count_conflict_path(|counts| counts.slot_fallback += 1);
            #[cfg(feature = "execution-evidence")]
            crate::kernel::execution_evidence::route(
                crate::kernel::execution_evidence::Phase::ConflictCandidates,
                crate::kernel::execution_evidence::Route::ScratchFallback,
            );
            return Ok(false);
        }
        if execution.coordinator_parallel()
            && view.read.committed.live_order.len() >= CONFLICT_PARALLEL_DISCOVERY_ROWS
        {
            let view = &view;
            // 测试构建的完整扫描 oracle 是协调器线程局部开关；池线程读不到，先在这里取出。
            #[cfg(test)]
            let full_scan = CONFLICT_FULL_SCAN.with(std::cell::Cell::get);
            #[cfg(not(test))]
            let full_scan = false;
            let discovered = execution.install(|| {
                discover_conflict_inputs_parallel(view, execution, delta_s, full_scan, true, inputs)
            })?;
            if !discovered {
                #[cfg(test)]
                count_conflict_path(|counts| counts.slot_fallback += 1);
                #[cfg(feature = "execution-evidence")]
                crate::kernel::execution_evidence::route(
                    crate::kernel::execution_evidence::Phase::ConflictCandidates,
                    crate::kernel::execution_evidence::Route::ScratchFallback,
                );
                return Ok(false);
            }
        } else {
            let mut active_index = 0_usize;
            for (sequence, vehicle) in view.read.committed.live_order.iter().copied().enumerate() {
                let Some(state) = view.read.vehicle_state(vehicle) else {
                    continue;
                };
                if state.status != VehicleStatus::Active {
                    continue;
                }
                // cache_index 在 reservation 和可达性筛选之前递增：Active
                // 紧凑位与融合循环保持一致，跳过车辆不占候选但占缓存位。
                let cache_index = active_index;
                active_index += 1;
                if view.conflict.reservation(vehicle).is_some() {
                    continue;
                }
                if !cached_gate_may_be_reached(
                    view.read,
                    view.motion_cache,
                    &state,
                    sequence,
                    cache_index,
                    delta_s,
                ) {
                    continue;
                }
                let sequence =
                    u32::try_from(sequence).map_err(|_| StepError::ConflictInvariantViolation)?;
                inputs.push((vehicle, sequence, cache_index, state));
            }
        }
        let workload = inputs.len();
        if workload == 0 {
            #[cfg(test)]
            count_conflict_path(|counts| counts.fused += 1);
            #[cfg(feature = "execution-evidence")]
            crate::kernel::execution_evidence::route(
                crate::kernel::execution_evidence::Phase::ConflictCandidates,
                crate::kernel::execution_evidence::Route::FusedEmpty,
            );
            return Ok(true);
        }
        #[cfg(test)]
        let forced = conflict_dispatch_forced();
        #[cfg(not(test))]
        let forced = false;
        if workload < CONFLICT_DISPATCH_MIN_ACTIVE && !(forced && workload > 0) {
            #[cfg(test)]
            count_conflict_path(|counts| counts.fused += 1);
            #[cfg(feature = "execution-evidence")]
            crate::kernel::execution_evidence::route(
                crate::kernel::execution_evidence::Phase::ConflictCandidates,
                crate::kernel::execution_evidence::Route::FusedBelowThreshold,
            );
            return Ok(false);
        }
        // 槽位不复位清空：闭包逐槽以本拍报告替换上拍报告并回收其段 Vec
        // 容量（协调器单写者；失败未消费报告在下一拍同路径清理，backing
        // 峰值由 retained 计账）。工作集收缩时 resize 截断多余槽位。
        let slots = &mut self.workspace.conflict_slots;
        #[cfg(test)]
        let slot_injected = conflict_injection::slot_reserve_injected(self.binding.world_id);
        #[cfg(not(test))]
        let slot_injected = false;
        // W2：保留 len 后 additional = workload - len；相同/收缩 workload
        // 不得因旧 len 产生额外增长需求。
        if slots
            .try_reserve(workload.saturating_sub(slots.len()))
            .is_err()
            || slot_injected
        {
            #[cfg(test)]
            count_conflict_path(|counts| counts.slot_fallback += 1);
            #[cfg(feature = "execution-evidence")]
            crate::kernel::execution_evidence::route(
                crate::kernel::execution_evidence::Phase::ConflictCandidates,
                crate::kernel::execution_evidence::Route::ScratchFallback,
            );
            return Ok(false);
        }
        // 调度统计在可选槽位预留成功后才登记：回退拍只计 slot_fallback，
        // 与 dispatched/fused 互斥。
        #[cfg(test)]
        count_conflict_path(|counts| counts.dispatched += 1);
        #[cfg(feature = "execution-evidence")]
        crate::kernel::execution_evidence::route(
            crate::kernel::execution_evidence::Phase::ConflictCandidates,
            crate::kernel::execution_evidence::Route::Dispatched,
        );
        slots.resize(workload, crate::kernel::execution::DispatchSlot::Pending);
        // 块数 = 线程数 × 2 与候选工作集取较小者；语义中立（与 P5 同默认值）。
        let chunk_count = execution
            .dispatch_threads()
            .saturating_mul(2)
            .clamp(1, workload);
        let chunk_size = workload.div_ceil(chunk_count).max(1);
        // R5 表述注记：P3 任务以完整多段报告回报、永不早退，领域错误在
        // 协调器规范消费按发现序首错——first_error 恒为 MAX，仅作为
        // try_for_each_chunk 协议的占位形参；DispatchStats.extra_work 因此
        // 恒为 0，不反映报告内错误后的多做工作，不得用于该口径的统计。
        let first_error = std::sync::atomic::AtomicUsize::new(usize::MAX);
        // 块级计数诊断按协调器开关分配/记录；任务内以捕获的布尔为准。
        #[cfg(test)]
        let diagnostics = CONFLICT_WORK_DIAGNOSTICS.with(std::cell::Cell::get);
        #[cfg(not(test))]
        #[allow(unused_variables)]
        let diagnostics = false;
        #[cfg(test)]
        let chunk_records = diagnostics.then(|| {
            (0..chunk_count)
                .map(|_| ConflictWorkChunkRecord::default())
                .collect::<Vec<_>>()
        });
        #[cfg(test)]
        let tls_baseline = diagnostics.then(conflict_tls_snapshot);
        // 各块写完报告后顺带统计并行消费的分段载荷数，消费时按块分段，省去
        // 单独一遍统计分派。
        let chunk_stats: [std::sync::Mutex<ConsumeStat>; CONSUME_MAX_PARTS] =
            std::array::from_fn(|_| std::sync::Mutex::new(ConsumeStat::default()));
        let compute =
            |_chunk_view: crate::kernel::phase::StepReadView<'_>,
             start: usize,
             chunk: &mut [crate::kernel::execution::DispatchSlot<CandidateReport>]| {
                #[cfg(test)]
                let chunk_baseline = diagnostics.then(conflict_tls_snapshot);
                let mut stat = ConsumeStat::default();
                for (offset, slot) in chunk.iter_mut().enumerate() {
                    let index = start + offset;
                    let (vehicle, sequence, cache_index, state) =
                        self.workspace.conflict_inputs[index];
                    // W1：回收上拍槽位状态的段暂存 backing（五个变体统一
                    // 经 into_scratch——含未消费后缀的 None/Staged/Failed）
                    // 作本拍任务暂存；Unmaterialized/失败语义不变。
                    let mut scratch = match core::mem::replace(
                        slot,
                        crate::kernel::execution::DispatchSlot::Pending,
                    ) {
                        crate::kernel::execution::DispatchSlot::Done(Ok(report)) => {
                            report.into_scratch()
                        }
                        _ => CandidateScratch::default(),
                    };
                    scratch.cells.clear();
                    scratch.claims.clear();
                    *slot = crate::kernel::execution::DispatchSlot::Done(Ok(view
                        .evaluate_candidate(
                            SequencedVehicleState {
                                state,
                                update_sequence: sequence,
                            },
                            index,
                            cache_index,
                            delta_s,
                            tick,
                            &mut scratch,
                        )));
                    stat.note(
                        slot,
                        view.motion_cache
                            .get(cache_index)
                            .is_some_and(|entry| entry.vehicle == vehicle),
                    );
                }
                if let Some(cell) = chunk_stats.get(start / chunk_size) {
                    *cell
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner) = stat;
                }
                #[cfg(test)]
                if let (Some(records), Some(baseline)) = (&chunk_records, chunk_baseline) {
                    records[start / chunk_size].store_deltas(baseline);
                }
            };
        let dispatch_stats =
            execution.try_for_each_chunk(view.read, slots, &first_error, chunk_size, compute);
        #[cfg(test)]
        {
            if let (Some(baseline), Some(records)) = (tls_baseline, &chunk_records) {
                aggregate_conflict_tls(baseline, records);
            }
            crate::kernel::execution::note_last_dispatch_stats(dispatch_stats);
            LAST_CONFLICT_DISPATCH_STATS.with(|cell| cell.set(Some(dispatch_stats)));
            if let Some(position) = CONFLICT_SLOT_GAP.with(std::cell::Cell::get)
                && let Some(slot) = slots.get_mut(position)
            {
                // 完成前沿不变量注入：首错之前出现未计算槽位，协调器须检出。
                *slot = crate::kernel::execution::DispatchSlot::Pending;
            }
        }
        #[cfg(not(test))]
        let _ = dispatch_stats;
        // 槽位表暂移出工作区，按引用原位消费：只读用得上的字段，不把
        // 整个报告搬出再写回（报告由池线程写成，整块搬运多付跨核缓存行）。
        let mut slots = core::mem::take(&mut self.workspace.conflict_slots);
        let chunk_stats = chunk_stats.map(|cell| {
            cell.into_inner()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
        });
        // 测试注入在分派后改动了槽位时，分派中的统计已过时。
        #[cfg(test)]
        let chunk_stats_valid = CONFLICT_SLOT_GAP.with(std::cell::Cell::get).is_none();
        #[cfg(not(test))]
        let chunk_stats_valid = true;
        let parallel = self.consume_conflict_cache_parallel(
            execution,
            &mut slots,
            chunk_stats_valid.then_some((&chunk_stats[..], chunk_size)),
        );
        let result = match parallel {
            Some(mut consumed) => {
                if self.consume_resource_hits_parallel(execution, &mut slots, &consumed) {
                    Ok(())
                } else {
                    self.consume_conflict_serial_hits(&mut slots, &mut consumed.hits, tick)
                }
            }
            None => self.consume_conflict_slots(&mut slots, tick),
        };
        self.workspace.conflict_slots = slots;
        result.map(|()| true)
    }

    pub(super) fn prepare_resource_candidate(
        &mut self,
        state: VehicleState,
        update_sequence: u32,
        tick: u64,
        gate: EvaluatedGate,
    ) -> Result<(), StepError> {
        let EvaluatedGate {
            anchor,
            passage,
            range,
            kind,
            waiting_zone,
        } = gate;
        let gate_hop = anchor.hop;
        let maneuver_index = anchor.maneuver_occurrence_index;
        self.workspace.conflict_motion_by_vehicle[state.handle.index() as usize] =
            Some(ConflictMotionPlan {
                gate_hop,
                outcome: ConflictDecisionOutcome::NotEvaluated,
                grant_index: None,
            });
        self.workspace
            .conflict_table_writes
            .motion
            .note(state.handle.index() as usize);
        let stable_passage = if range.len != 0 {
            passage.ok_or(StepError::ConflictInvariantViolation)?
        } else {
            // pure Waiting 没有 passage；eligibility 不持久化空 Conflict identity。
            let priority = None;
            let key = ConflictCandidateOrderKey::new(
                kind,
                priority,
                tick,
                state
                    .waiting_membership
                    .map(|member| member.admission_sequence),
                update_sequence,
            );
            self.workspace.conflict_candidates.push(ConflictCandidate {
                vehicle: state.handle,
                vehicle_update_sequence: update_sequence,
                key,
                anchor,
                passage: None,
                passage_range: None,
                cells_start: self.workspace.conflict_candidate_cells.len(),
                cells_end: self.workspace.conflict_candidate_cells.len(),
                downstream_start: self.workspace.conflict_candidate_downstream.len(),
                downstream_end: self.workspace.conflict_candidate_downstream.len(),
                downstream_target: None,
                follower_min_gap_mm: 0,
                waiting_zone,
                preflight_no_grant: None,
            });
            return Ok(());
        };

        let eligibility = ConflictEligibilityState::update(
            self.committed
                .conflict_eligibility
                .get(state.handle.index() as usize)
                .copied()
                .flatten(),
            stable_passage,
            true,
            tick,
        )
        .ok_or(StepError::ConflictInvariantViolation)?;
        self.workspace.conflict_next_eligibility[state.handle.index() as usize] = Some(eligibility);
        self.workspace
            .conflict_table_writes
            .next
            .note(state.handle.index() as usize);

        let passage_end = range
            .start
            .checked_add(range.len)
            .ok_or(StepError::ConflictInvariantViolation)?;
        if self
            .compiled_route(state.route)
            .and_then(|compiled| {
                compiled
                    .conflicts
                    .get(range.start as usize..passage_end as usize)
            })
            .is_none()
        {
            return Err(StepError::ConflictInvariantViolation);
        }
        let passage_range = ConflictPassageRange::new(
            state.route,
            maneuver_index,
            gate_hop,
            range.start,
            range.len,
        )
        .ok_or(StepError::ConflictInvariantViolation)?;
        let mut priority = None;
        let mut preflight_no_grant = None;
        let class = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(state.profile)
            .ok_or(StepError::ConflictInvariantViolation)?
            .class();
        self.workspace.conflict_cell_work.clear();
        #[cfg(test)]
        if conflict_reserve_probe(
            ConflictReserveSite::CellWork,
            range.len as usize,
            self.workspace.conflict_cell_work.len(),
            self.workspace.conflict_cell_work.capacity(),
            conflict_injection::cell_work_reserve_injected(self.binding.world_id),
        ) {
            return Err(StepError::ConflictScratchAllocFailed);
        }
        reserve(&mut self.workspace.conflict_cell_work, range.len as usize)?;
        // 共用领域段：cell 字段求值与分发任务同一实现（policy 每候选取
        // 一次；融合 sink = workspace cell 工作区，预留已在上面 F1 原位完成）。
        let policy = self
            .binding
            .policy_binding
            .policy(&self.binding.revision)
            .ok_or(StepError::ConflictInvariantViolation)?;
        let view = ConflictTaskView {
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
            waiting_plans: &self.workspace.waiting_plans,
            waiting_plan_by_vehicle: &self.workspace.waiting_plan_by_vehicle,
            motion_cache: &self.workspace.motion_cache,
            motion_previews: &self.workspace.motion_previews,
        };
        for occurrence_index in range.start..passage_end {
            #[cfg(test)]
            crate::kernel::conflict::count_conflict_work(|counts| counts.visited_passages += 1);
            let occurrence = *self
                .compiled_route(state.route)
                .and_then(|compiled| compiled.conflicts.get(occurrence_index as usize))
                .ok_or(StepError::ConflictInvariantViolation)?;
            view.collect_occurrence_fields(
                state,
                occurrence,
                policy,
                class,
                kind,
                OccurrenceFieldSink {
                    cells: &mut self.workspace.conflict_cell_work,
                    priority: &mut priority,
                    preflight_no_grant: &mut preflight_no_grant,
                },
            )?;
        }
        #[cfg(test)]
        let sparse_sort =
            crate::kernel::sparse_cost_research::begin(3, self.workspace.conflict_cell_work.len());
        self.workspace.conflict_cell_work.sort_unstable();
        self.workspace.conflict_cell_work.dedup();
        #[cfg(test)]
        drop(sparse_sort);
        let cells_start = self.workspace.conflict_candidate_cells.len();
        #[cfg(test)]
        if conflict_reserve_probe(
            ConflictReserveSite::CandidateCells,
            self.workspace.conflict_cell_work.len(),
            self.workspace.conflict_candidate_cells.len(),
            self.workspace.conflict_candidate_cells.capacity(),
            conflict_injection::cells_reserve_injected(self.binding.world_id),
        ) {
            return Err(StepError::ConflictScratchAllocFailed);
        }
        reserve(
            &mut self.workspace.conflict_candidate_cells,
            self.workspace.conflict_cell_work.len(),
        )?;
        self.workspace
            .conflict_candidate_cells
            .extend_from_slice(&self.workspace.conflict_cell_work);

        self.workspace.conflict_downstream_work.clear();
        let mut downstream_target = None;
        if preflight_no_grant.is_none() {
            match self.prepare_candidate_downstream(state, passage_range, gate_hop) {
                Ok(target) => downstream_target = Some(target),
                Err(ConflictAcquireError::NoGrant(reason)) => {
                    preflight_no_grant =
                        Some(map_acquire_error(ConflictAcquireError::NoGrant(reason))?);
                }
                Err(ConflictAcquireError::InvalidBundle | ConflictAcquireError::Capacity) => {
                    return Err(StepError::ConflictInvariantViolation);
                }
                Err(ConflictAcquireError::ScratchAllocFailed) => {
                    return Err(StepError::ConflictScratchAllocFailed);
                }
            }
        }
        let downstream_start = self.workspace.conflict_candidate_downstream.len();
        #[cfg(test)]
        if conflict_reserve_probe(
            ConflictReserveSite::DownstreamPool,
            self.workspace.conflict_downstream_work.len(),
            self.workspace.conflict_candidate_downstream.len(),
            self.workspace.conflict_candidate_downstream.capacity(),
            conflict_injection::downstream_pool_reserve_injected(self.binding.world_id),
        ) {
            return Err(StepError::ConflictScratchAllocFailed);
        }
        reserve(
            &mut self.workspace.conflict_candidate_downstream,
            self.workspace.conflict_downstream_work.len(),
        )?;
        self.workspace
            .conflict_candidate_downstream
            .extend_from_slice(&self.workspace.conflict_downstream_work);

        let key = ConflictCandidateOrderKey::new(
            kind,
            priority,
            eligibility.first_eligible_tick(),
            state
                .waiting_membership
                .map(|member| member.admission_sequence),
            update_sequence,
        );
        self.workspace.conflict_candidates.push(ConflictCandidate {
            vehicle: state.handle,
            vehicle_update_sequence: update_sequence,
            key,
            anchor,
            passage: Some(stable_passage),
            passage_range: Some(passage_range),
            cells_start,
            cells_end: self.workspace.conflict_candidate_cells.len(),
            downstream_start,
            downstream_end: self.workspace.conflict_candidate_downstream.len(),
            downstream_target,
            follower_min_gap_mm: self
                .binding
                .revision
                .traffic()
                .relations()
                .vehicle_profile(state.profile)
                .ok_or(StepError::ConflictInvariantViolation)?
                .min_gap_mm(),
            waiting_zone,
            preflight_no_grant,
        });
        Ok(())
    }

    /// 为候选派生下游物理资源声明，并检查存储边界、前车间隙与停车锚点。
    pub(crate) fn prepare_candidate_downstream(
        &mut self,
        state: VehicleState,
        range: ConflictPassageRange,
        gate_hop: u32,
    ) -> Result<DownstreamRoutePoint, ConflictAcquireError> {
        // 共用领域段：F4 之前的前置计划检查与分发任务同一实现。
        let view = ConflictTaskView {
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
            waiting_plans: &self.workspace.waiting_plans,
            waiting_plan_by_vehicle: &self.workspace.waiting_plan_by_vehicle,
            motion_cache: &self.workspace.motion_cache,
            motion_previews: &self.workspace.motion_previews,
        };
        let plan = view
            .downstream_plan_prechecks(state, range, gate_hop)
            .map_err(|error| match error {
                DownstreamEvalError::NoGrant => ConflictAcquireError::NoGrant(
                    ConflictResourceNoGrant::DownstreamStorageBoundary,
                ),
                DownstreamEvalError::Invariant => ConflictAcquireError::InvalidBundle,
            })?;
        #[cfg(test)]
        if conflict_reserve_probe(
            ConflictReserveSite::DownstreamWork,
            plan.raw_interval_capacity(),
            self.workspace.conflict_downstream_work.len(),
            self.workspace.conflict_downstream_work.capacity(),
            conflict_injection::downstream_work_reserve_injected(self.binding.world_id),
        ) {
            return Err(ConflictAcquireError::ScratchAllocFailed);
        }
        reserve(
            &mut self.workspace.conflict_downstream_work,
            plan.raw_interval_capacity(),
        )
        .map_err(|_| ConflictAcquireError::ScratchAllocFailed)?;
        // 共用领域段：F4 后的区间填充与分发任务同一实现。
        view.fill_downstream_claims(
            plan.route(),
            plan.plan,
            &mut self.workspace.conflict_downstream_work,
            plan.raw_interval_capacity(),
        )
        .map_err(|_| ConflictAcquireError::InvalidBundle)?;
        Ok(plan.target())
    }
}
