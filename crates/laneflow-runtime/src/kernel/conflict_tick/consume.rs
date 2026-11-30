use super::decision::{
    ConflictCandidate, ConflictNoGrantReason, ConflictRouteAnchor, EvaluatedGate,
};
use super::schedule::{CONSUME_MAX_PARTS, CONSUME_PARALLEL_ROWS};
use super::task_view::{
    CacheUpdates, CandidateReport, CandidateResource, CandidateScratch, CellsSegment,
    DownstreamEvalError, DownstreamFillError, DownstreamSegment, ResourceShape, ResourceStage,
    resource_shape,
};
#[cfg(test)]
use super::*;
use super::{map_acquire_error, reserve};
use crate::kernel::conflict::{ConflictAcquireError, ConflictCandidateOrderKey};
use crate::{
    ConflictPassageRange, ConflictResourceNoGrant, GateCandidateKind, StepError, VehicleHandle,
    VehicleState,
};

impl crate::kernel::phase::StepWorkspace<'_> {
    /// 并行消费与顺序无关的部分：各报告的缓存更新（缓存行按 cache 下标独占；
    /// 完整预览与基础载荷按段序前缀和追加，不原位覆盖）与 staged 决定（随后
    /// 整体排序），已消费的 None/Staged 槽位原地改为 Spent。资源、失败与
    /// 异常槽位记入 `hits`，由协调器按发现序处理。缓存下标不严格递增、
    /// 预留失败或下标越界时不做任何改动并返回 `None`，交回逐槽串行消费。
    /// 首个错误之后的缓存与决定也已写入；出错的一拍整体作废，这些暂存
    /// 在下次尝试开头清空。同一遍顺带统计各段资源候选的追加形状，供
    /// `consume_resource_hits_parallel` 判断能否并行追加。`chunk_stats` 是分派
    /// 各块（长 `chunk_size`）写报告时已统计好的分段载荷数；给出时按块分段，
    /// 不再单独统计。
    pub(super) fn consume_conflict_cache_parallel<'r>(
        &mut self,
        execution: &'r crate::kernel::execution::ExecutionResources,
        slots: &mut [crate::kernel::execution::DispatchSlot<CandidateReport>],
        chunk_stats: Option<(&[ConsumeStat], usize)>,
    ) -> Option<ConsumedHits<'r>> {
        use crate::kernel::execution::DispatchSlot;
        use crate::kernel::tick::{MotionBasis, MotionCacheEntry, MotionPreview};
        let inputs = &self.workspace.conflict_inputs;
        let count = inputs.len().min(slots.len());
        if count < CONSUME_PARALLEL_ROWS || !execution.coordinator_parallel() {
            return None;
        }
        // 缓存下标严格递增时，各段的缓存行是互不重叠的连续区间。
        if inputs[..count]
            .windows(2)
            .any(|pair| pair[0].2 >= pair[1].2)
        {
            return None;
        }
        fn cache_of(slot: &DispatchSlot<CandidateReport>) -> Option<&CacheUpdates> {
            match slot {
                DispatchSlot::Done(Ok(
                    CandidateReport::None { cache, .. }
                    | CandidateReport::Staged { cache, .. }
                    | CandidateReport::Failed { cache, .. },
                )) => Some(cache),
                DispatchSlot::Done(Ok(CandidateReport::Resource { resource, .. })) => {
                    Some(&resource.cache)
                }
                _ => None,
            }
        }
        let mut stats = [ConsumeStat::default(); CONSUME_MAX_PARTS];
        let (parts, span) = match chunk_stats {
            Some((chunk_stats, chunk_size))
                if chunk_size > 0 && count.div_ceil(chunk_size) <= chunk_stats.len() =>
            {
                let parts = count.div_ceil(chunk_size);
                stats[..parts].copy_from_slice(&chunk_stats[..parts]);
                (parts, chunk_size)
            }
            _ => {
                let parts = execution
                    .dispatch_threads()
                    .saturating_mul(4)
                    .min(CONSUME_MAX_PARTS)
                    .min(count)
                    .max(1);
                let span = count.div_ceil(parts).max(1);
                let parts = count.div_ceil(span);
                let motion_cache = &self.workspace.motion_cache;
                let slots = &*slots;
                execution.for_each_part(&mut stats[..parts], 1, |part, stat| {
                    let stat = &mut stat[0];
                    let start = part * span;
                    let end = (start + span).min(count);
                    for (index, slot) in slots.iter().enumerate().take(end).skip(start) {
                        let (vehicle, _, cache_index, _) = inputs[index];
                        stat.note(
                            slot,
                            motion_cache
                                .get(cache_index)
                                .is_some_and(|entry| entry.vehicle == vehicle),
                        );
                    }
                });
                (parts, span)
            }
        };
        let stats = &stats[..parts];
        let total_previews: usize = stats.iter().map(|stat| stat.previews).sum();
        let total_bases: usize = stats.iter().map(|stat| stat.bases).sum();
        let total_decisions: usize = stats.iter().map(|stat| stat.decisions).sum();
        let previews_from = self.workspace.motion_previews.len();
        let bases_from = self.workspace.motion_bases.len();
        let decisions_from = self.workspace.conflict_staged_decisions.len();
        let fits = |from: usize, total: usize| {
            from.checked_add(total)
                .is_some_and(|last| u32::try_from(last).is_ok())
        };
        let mut hits = execution.sparse_indices()?;
        hits.clear();
        if !fits(previews_from, total_previews)
            || !fits(bases_from, total_bases)
            || hits.try_reserve(count).is_err()
            || self
                .workspace
                .motion_previews
                .try_reserve(total_previews)
                .is_err()
            || self
                .workspace
                .motion_bases
                .try_reserve(total_bases)
                .is_err()
            || reserve(
                &mut self.workspace.conflict_staged_decisions,
                total_decisions,
            )
            .is_err()
        {
            return None;
        }
        hits.resize(count, 0);
        if let Some(filler) = stats.iter().find_map(|stat| stat.first_preview) {
            self.workspace
                .motion_previews
                .resize(previews_from + total_previews, filler);
        }
        if let Some(filler) = stats.iter().find_map(|stat| stat.first_basis) {
            self.workspace
                .motion_bases
                .resize(bases_from + total_bases, filler);
        }
        if let Some(filler) = stats.iter().find_map(|stat| stat.first_decision) {
            self.workspace
                .conflict_staged_decisions
                .resize(decisions_from + total_decisions, filler);
        }
        struct PartOutput<'a> {
            slots: &'a mut [DispatchSlot<CandidateReport>],
            rows: &'a mut [MotionCacheEntry],
            rows_from: usize,
            previews: &'a mut [MotionPreview],
            previews_at: usize,
            bases: &'a mut [MotionBasis],
            bases_at: usize,
            decisions: &'a mut [crate::ConflictDecision],
            hits: &'a mut [u32],
            found: usize,
            resources: ResourcePartStat,
        }
        let inputs = &self.workspace.conflict_inputs;
        let binding = self.binding;
        let mut resources = [ResourcePartStat::default(); CONSUME_MAX_PARTS];
        let found: [usize; CONSUME_MAX_PARTS] = {
            let mut work: [Option<PartOutput<'_>>; CONSUME_MAX_PARTS] =
                std::array::from_fn(|_| None);
            let mut slots_rest = &mut slots[..count];
            let mut rows_rest: &mut [MotionCacheEntry] = &mut self.workspace.motion_cache;
            let mut rows_at = 0;
            let mut previews_rest: &mut [MotionPreview] =
                &mut self.workspace.motion_previews[previews_from..];
            let mut bases_rest: &mut [MotionBasis] = &mut self.workspace.motion_bases[bases_from..];
            let mut decisions_rest: &mut [crate::ConflictDecision] =
                &mut self.workspace.conflict_staged_decisions[decisions_from..];
            let mut hits_rest: &mut [u32] = &mut hits;
            let (mut previews_at, mut bases_at) = (previews_from, bases_from);
            for (part, (slot, stat)) in work.iter_mut().zip(stats).enumerate() {
                let start = part * span;
                let len = span.min(count - start);
                // 本段缓存行从首个输入的缓存下标起，到下一段首个输入的缓存下标止。
                let rows_end = if start + len < count {
                    inputs[start + len].2
                } else {
                    usize::MAX
                }
                .min(rows_at + rows_rest.len());
                let rows_from = rows_at;
                let (rows, rows_tail) =
                    std::mem::take(&mut rows_rest).split_at_mut(rows_end.max(rows_at) - rows_at);
                rows_rest = rows_tail;
                rows_at = rows_end.max(rows_at);
                let (part_slots, slots_tail) = std::mem::take(&mut slots_rest).split_at_mut(len);
                slots_rest = slots_tail;
                let (previews, previews_tail) =
                    std::mem::take(&mut previews_rest).split_at_mut(stat.previews);
                previews_rest = previews_tail;
                let (bases, bases_tail) = std::mem::take(&mut bases_rest).split_at_mut(stat.bases);
                bases_rest = bases_tail;
                let (decisions, decisions_tail) =
                    std::mem::take(&mut decisions_rest).split_at_mut(stat.decisions);
                decisions_rest = decisions_tail;
                let (part_hits, hits_tail) = std::mem::take(&mut hits_rest).split_at_mut(len);
                hits_rest = hits_tail;
                *slot = Some(PartOutput {
                    slots: part_slots,
                    rows,
                    rows_from,
                    previews,
                    previews_at,
                    bases,
                    bases_at,
                    decisions,
                    hits: part_hits,
                    found: 0,
                    resources: ResourcePartStat::default(),
                });
                previews_at += stat.previews;
                bases_at += stat.bases;
            }
            execution.for_each_part(&mut work[..parts], 1, |part, output| {
                let Some(out) = output[0].as_mut() else {
                    return;
                };
                let start = part * span;
                let (mut previews_done, mut bases_done, mut decisions_done) = (0, 0, 0);
                for (offset, slot) in out.slots.iter_mut().enumerate() {
                    let index = start + offset;
                    let (vehicle, sequence, cache_index, state) = inputs[index];
                    if let Some(cache) = cache_of(slot)
                        && let Some(entry) = cache_index
                            .checked_sub(out.rows_from)
                            .and_then(|row| out.rows.get_mut(row))
                            .filter(|entry| entry.vehicle == vehicle)
                    {
                        if let Some(horizon) = cache.horizon {
                            entry.horizon = Some(horizon);
                        }
                        if let Some(preview) = cache.preview {
                            out.previews[previews_done] = preview;
                            previews_done += 1;
                            entry.preview_index = std::num::NonZeroU32::new(
                                u32::try_from(out.previews_at + previews_done)
                                    .expect("preview index fits u32"),
                            );
                        }
                        if let Some(basis) = cache.basis {
                            out.bases[bases_done] = basis;
                            bases_done += 1;
                            entry.basis_index = std::num::NonZeroU32::new(
                                u32::try_from(out.bases_at + bases_done)
                                    .expect("basis index fits u32"),
                            );
                        }
                    }
                    match slot {
                        DispatchSlot::Done(Ok(report @ CandidateReport::None { .. })) => {
                            *report = CandidateReport::Spent(report.take_scratch());
                        }
                        DispatchSlot::Done(Ok(report @ CandidateReport::Staged { .. })) => {
                            if let CandidateReport::Staged { decision, .. } = report {
                                out.decisions[decisions_done] = *decision;
                                decisions_done += 1;
                            }
                            *report = CandidateReport::Spent(report.take_scratch());
                        }
                        DispatchSlot::Done(Ok(report)) => {
                            out.hits[out.found] =
                                u32::try_from(index).expect("conflict input index fits u32");
                            out.found += 1;
                            out.resources
                                .add(resource_shape(binding, vehicle, sequence, state, report));
                        }
                        _ => {
                            out.hits[out.found] =
                                u32::try_from(index).expect("conflict input index fits u32");
                            out.found += 1;
                            out.resources.add(None);
                        }
                    }
                }
            });
            for (stat, output) in resources.iter_mut().zip(&work) {
                if let Some(out) = output {
                    *stat = out.resources;
                }
            }
            std::array::from_fn(|part| work[part].as_ref().map_or(0, |out| out.found))
        };
        // 记下各段命中数：hits[段首] 起的前 found 项有效，其余清零以免误读。
        for part in 0..parts {
            let start = part * span;
            let len = span.min(count - start);
            hits[start + found[part]..start + len].fill(u32::MAX);
        }
        Some(ConsumedHits {
            hits,
            parts,
            span,
            found,
            resources,
        })
    }

    /// 并行追加并行消费留下的资源候选：各段按前缀和定位候选、cells 与
    /// downstream 的写入区间，并行写入；逐车运动计划与资格仍按发现序串行写。
    /// 任一命中不是无错误、无补算段的资源候选，或任一追加需要真实增长时，
    /// 不做任何改动并返回 `false`，交回逐槽串行处理（保持错误位置、预留
    /// 检查点与容量增长不变）。cell/downstream 工作区按串行路径的终态写回
    /// 最后一个 Computed 候选的内容。
    pub(super) fn consume_resource_hits_parallel(
        &mut self,
        execution: &crate::kernel::execution::ExecutionResources,
        slots: &mut [crate::kernel::execution::DispatchSlot<CandidateReport>],
        consumed: &ConsumedHits<'_>,
    ) -> bool {
        use crate::kernel::execution::DispatchSlot;
        let stats = &consumed.resources[..consumed.parts];
        if stats.iter().any(|stat| !stat.simple) {
            return false;
        }
        let total_candidates: usize = stats.iter().map(|stat| stat.candidates).sum();
        let total_cells: usize = stats.iter().map(|stat| stat.cells).sum();
        let total_claims: usize = stats.iter().map(|stat| stat.claims).sum();
        let cell_work = stats.iter().map(|stat| stat.cell_work).max().unwrap_or(0);
        let downstream_work = stats
            .iter()
            .map(|stat| stat.downstream_work)
            .max()
            .unwrap_or(0);
        let binding = self.binding;
        let workspace = &mut *self.workspace;
        fn spare<T>(values: &Vec<T>) -> usize {
            values.capacity() - values.len()
        }
        if spare(&workspace.conflict_candidates) < total_candidates
            || spare(&workspace.conflict_candidate_cells) < total_cells
            || spare(&workspace.conflict_candidate_downstream) < total_claims
            || workspace.conflict_cell_work.capacity() < cell_work
            || workspace.conflict_downstream_work.capacity() < downstream_work
        {
            return false;
        }
        let candidates_from = workspace.conflict_candidates.len();
        let cells_from = workspace.conflict_candidate_cells.len();
        let claims_from = workspace.conflict_candidate_downstream.len();
        if let Some(filler) = stats.iter().find_map(|stat| stat.first_candidate) {
            workspace
                .conflict_candidates
                .resize(candidates_from + total_candidates, filler);
        }
        if let Some(filler) = stats.iter().find_map(|stat| stat.first_cell) {
            workspace
                .conflict_candidate_cells
                .resize(cells_from + total_cells, filler);
        }
        if let Some(filler) = stats.iter().find_map(|stat| stat.first_claim) {
            workspace
                .conflict_candidate_downstream
                .resize(claims_from + total_claims, filler);
        }
        struct ResourceOutput<'a> {
            candidates: &'a mut [ConflictCandidate],
            cells: &'a mut [crate::ConflictPassageAddress],
            cells_at: usize,
            claims: &'a mut [crate::DownstreamInterval],
            claims_at: usize,
        }
        let span = consumed.span;
        let hits = &consumed.hits;
        {
            let inputs = &workspace.conflict_inputs;
            let mut work: [Option<ResourceOutput<'_>>; CONSUME_MAX_PARTS] =
                std::array::from_fn(|_| None);
            let mut candidates_rest: &mut [ConflictCandidate] =
                &mut workspace.conflict_candidates[candidates_from..];
            let mut cells_rest: &mut [crate::ConflictPassageAddress] =
                &mut workspace.conflict_candidate_cells[cells_from..];
            let mut claims_rest: &mut [crate::DownstreamInterval] =
                &mut workspace.conflict_candidate_downstream[claims_from..];
            let (mut cells_at, mut claims_at) = (cells_from, claims_from);
            for (slot, stat) in work.iter_mut().zip(stats) {
                let (candidates, candidates_tail) =
                    std::mem::take(&mut candidates_rest).split_at_mut(stat.candidates);
                candidates_rest = candidates_tail;
                let (cells, cells_tail) = std::mem::take(&mut cells_rest).split_at_mut(stat.cells);
                cells_rest = cells_tail;
                let (claims, claims_tail) =
                    std::mem::take(&mut claims_rest).split_at_mut(stat.claims);
                claims_rest = claims_tail;
                *slot = Some(ResourceOutput {
                    candidates,
                    cells,
                    cells_at,
                    claims,
                    claims_at,
                });
                cells_at += stat.cells;
                claims_at += stat.claims;
            }
            let slots = &*slots;
            execution.for_each_part(&mut work[..consumed.parts], 1, |part, output| {
                let Some(out) = output[0].as_mut() else {
                    return;
                };
                let start = part * span;
                let (mut candidates_done, mut cells_done, mut claims_done) = (0, 0, 0);
                for &index in &hits[start..start + consumed.found[part]] {
                    let index = index as usize;
                    let (vehicle, sequence, _, state) = inputs[index];
                    let DispatchSlot::Done(Ok(report @ CandidateReport::Resource { scratch, .. })) =
                        &slots[index]
                    else {
                        continue;
                    };
                    // 形状已在统计遍按同一纯函数验证过。
                    let Some(shape) = resource_shape(binding, vehicle, sequence, state, report)
                    else {
                        continue;
                    };
                    let mut candidate = shape.candidate;
                    out.cells[cells_done..cells_done + shape.cells]
                        .copy_from_slice(&scratch.cells[..shape.cells]);
                    candidate.cells_start = out.cells_at + cells_done;
                    cells_done += shape.cells;
                    candidate.cells_end = out.cells_at + cells_done;
                    out.claims[claims_done..claims_done + shape.claims]
                        .copy_from_slice(&scratch.claims[..shape.claims]);
                    candidate.downstream_start = out.claims_at + claims_done;
                    claims_done += shape.claims;
                    candidate.downstream_end = out.claims_at + claims_done;
                    out.candidates[candidates_done] = candidate;
                    candidates_done += 1;
                }
            });
        }
        for part in 0..consumed.parts {
            let start = part * span;
            for &index in &hits[start..start + consumed.found[part]] {
                let index = index as usize;
                let vehicle = workspace.conflict_inputs[index].0.index() as usize;
                let slot = &mut slots[index];
                let DispatchSlot::Done(Ok(report)) = slot else {
                    continue;
                };
                let spent = report.take_scratch();
                if let CandidateReport::Resource { resource, .. } = &*report {
                    workspace.conflict_motion_by_vehicle[vehicle] = Some(resource.motion_plan);
                    workspace.conflict_table_writes.motion.note(vehicle);
                    if let Some(eligibility) = resource.next_eligibility {
                        workspace.conflict_next_eligibility[vehicle] = Some(eligibility);
                        workspace.conflict_table_writes.next.note(vehicle);
                    }
                }
                *slot = DispatchSlot::Done(Ok(CandidateReport::Spent(spent)));
            }
        }
        // 串行路径每个 Computed 候选先清空再填入两个工作区，终态只属最后一个。
        if let Some(last) = workspace.conflict_candidates[candidates_from..]
            .iter()
            .rev()
            .find(|candidate| candidate.passage.is_some())
        {
            workspace.conflict_cell_work.clear();
            workspace.conflict_cell_work.extend_from_slice(
                &workspace.conflict_candidate_cells[last.cells_start..last.cells_end],
            );
            workspace.conflict_downstream_work.clear();
            workspace.conflict_downstream_work.extend_from_slice(
                &workspace.conflict_candidate_downstream
                    [last.downstream_start..last.downstream_end],
            );
        }
        true
    }

    /// 按发现序处理并行消费留下的资源、失败与异常槽位；首个错误即返回。
    pub(super) fn consume_conflict_serial_hits(
        &mut self,
        slots: &mut [crate::kernel::execution::DispatchSlot<CandidateReport>],
        hits: &mut std::sync::MutexGuard<'_, Vec<u32>>,
        tick: u64,
    ) -> Result<(), StepError> {
        use crate::kernel::execution::DispatchSlot;
        for &index in hits.iter() {
            if index == u32::MAX {
                continue;
            }
            let index = index as usize;
            let (vehicle, sequence, _, state) = self.workspace.conflict_inputs[index];
            let slot = &mut slots[index];
            let report = match slot {
                DispatchSlot::Done(Ok(report)) => report,
                DispatchSlot::Done(Err(error)) => {
                    let error = *error;
                    *slot = DispatchSlot::Skipped;
                    return Err(error);
                }
                DispatchSlot::Pending | DispatchSlot::Skipped => {
                    *slot = DispatchSlot::Skipped;
                    return Err(StepError::ConflictInvariantViolation);
                }
            };
            let spent = report.take_scratch();
            let result = match &*report {
                CandidateReport::Resource { resource, .. } => self.consume_candidate_resource(
                    vehicle,
                    sequence,
                    state,
                    tick,
                    resource.clone(),
                    &spent,
                ),
                CandidateReport::Failed { error, .. } => Err(*error),
                // None/Staged 已在并行段消费；Spent 不得进入消费（每槽每拍一次）。
                CandidateReport::None { .. }
                | CandidateReport::Staged { .. }
                | CandidateReport::Spent(_) => Err(StepError::ConflictInvariantViolation),
            };
            *slot = DispatchSlot::Done(Ok(CandidateReport::Spent(spent)));
            result?;
        }
        Ok(())
    }

    pub(super) fn consume_conflict_slots(
        &mut self,
        slots: &mut [crate::kernel::execution::DispatchSlot<CandidateReport>],
        tick: u64,
    ) -> Result<(), StepError> {
        let count = self.workspace.conflict_inputs.len();
        for (index, slot) in slots.iter_mut().enumerate().take(count) {
            let (vehicle, sequence, cache_index, state) = self.workspace.conflict_inputs[index];
            let report = match slot {
                crate::kernel::execution::DispatchSlot::Done(Ok(report)) => report,
                crate::kernel::execution::DispatchSlot::Done(Err(error)) => {
                    let error = *error;
                    *slot = crate::kernel::execution::DispatchSlot::Skipped;
                    return Err(error);
                }
                crate::kernel::execution::DispatchSlot::Pending
                | crate::kernel::execution::DispatchSlot::Skipped => {
                    // 完成前沿不变量违例：缺失/跳过/旧 attempt 回报不得视为
                    // 成功或无结果。
                    *slot = crate::kernel::execution::DispatchSlot::Skipped;
                    return Err(StepError::ConflictInvariantViolation);
                }
            };
            let spent = report.take_scratch();
            let result = self.consume_conflict_candidate(
                vehicle,
                sequence,
                cache_index,
                state,
                report,
                &spent,
                tick,
            );
            // W1 统一回收路径：成功、错误、无候选、分支切换都在此处把报告
            // 的段暂存归还槽位（Spent = 明确失效 + backing 保留，下拍任务
            // 复用）；不得把已消费报告留作不明确状态。
            *slot = crate::kernel::execution::DispatchSlot::Done(Ok(CandidateReport::Spent(spent)));
            result?;
        }
        Ok(())
    }

    /// P3 规范消费（D3/D5）：按发现序先落缓存更新，再按报告施加共享写与
    /// 真实预留（F1/F2/F3b/F4/staged 原位，次序与融合逐行一致）；任务局部
    /// 暂存不足的段由协调器以同领域原语补算，不冒充领域分配失败。
    /// 统一回收：调用方先原位取出本报告的段暂存（Resource 随行的
    /// scratch；其余变体为空暂存），消费后无论结果如何都写回槽位 Spent。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn consume_conflict_candidate(
        &mut self,
        vehicle: VehicleHandle,
        update_sequence: u32,
        cache_index: usize,
        state: VehicleState,
        report: &CandidateReport,
        scratch: &CandidateScratch,
        tick: u64,
    ) -> Result<(), StepError> {
        match report {
            CandidateReport::None { cache, .. } => {
                self.apply_conflict_cache_updates(vehicle, cache_index, cache);
                Ok(())
            }
            CandidateReport::Staged {
                cache, decision, ..
            } => {
                self.apply_conflict_cache_updates(vehicle, cache_index, cache);
                reserve(&mut self.workspace.conflict_staged_decisions, 1).map(|()| {
                    self.workspace.conflict_staged_decisions.push(*decision);
                })
            }
            CandidateReport::Failed { cache, error, .. } => {
                self.apply_conflict_cache_updates(vehicle, cache_index, cache);
                Err(*error)
            }
            CandidateReport::Resource { resource, .. } => {
                self.apply_conflict_cache_updates(vehicle, cache_index, &resource.cache);
                self.consume_candidate_resource(
                    vehicle,
                    update_sequence,
                    state,
                    tick,
                    resource.clone(),
                    scratch,
                )
            }
            // Spent 不得进入消费循环（每槽每拍消费一次）；防御性按失效处理。
            CandidateReport::Spent(_) => Err(StepError::ConflictInvariantViolation),
        }
    }

    /// Resource 报告的消费：motion plan/eligibility 写 + stage 分发。
    pub(super) fn consume_candidate_resource(
        &mut self,
        vehicle: VehicleHandle,
        update_sequence: u32,
        state: VehicleState,
        tick: u64,
        resource: CandidateResource,
        scratch: &CandidateScratch,
    ) -> Result<(), StepError> {
        {
            self.workspace.conflict_motion_by_vehicle[vehicle.index() as usize] =
                Some(resource.motion_plan);
            self.workspace
                .conflict_table_writes
                .motion
                .note(vehicle.index() as usize);
            if let Some(eligibility) = resource.next_eligibility {
                self.workspace.conflict_next_eligibility[vehicle.index() as usize] =
                    Some(eligibility);
                self.workspace
                    .conflict_table_writes
                    .next
                    .note(vehicle.index() as usize);
            }
            match resource.stage {
                ResourceStage::PureWaitingEmpty {
                    key,
                    anchor,
                    waiting_zone,
                } => {
                    let cells_len = self.workspace.conflict_candidate_cells.len();
                    let downstream_len = self.workspace.conflict_candidate_downstream.len();
                    self.workspace.conflict_candidates.push(ConflictCandidate {
                        vehicle,
                        vehicle_update_sequence: update_sequence,
                        key,
                        anchor,
                        passage: None,
                        passage_range: None,
                        cells_start: cells_len,
                        cells_end: cells_len,
                        downstream_start: downstream_len,
                        downstream_end: downstream_len,
                        downstream_target: None,
                        follower_min_gap_mm: 0,
                        waiting_zone,
                        preflight_no_grant: None,
                    });
                    Ok(())
                }
                ResourceStage::CheckFailed(error) => Err(error),
                ResourceStage::Computed {
                    stable_passage,
                    passage_range,
                    gate_kind,
                    waiting_zone,
                    priority,
                    preflight_no_grant,
                    cells,
                    downstream,
                } => self.consume_computed_candidate(
                    vehicle,
                    update_sequence,
                    state,
                    tick,
                    resource.next_eligibility,
                    scratch,
                    stable_passage,
                    passage_range,
                    gate_kind,
                    waiting_zone,
                    priority,
                    preflight_no_grant,
                    cells,
                    downstream,
                ),
            }
        }
    }

    /// Computed 段消费：cells/downstream 各段按序施加真实预留与共享写；
    /// 段内失败与融合同位同序（F1 先于同车领域错误，F2 先于更晚的
    /// downstream 检查错误）。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn consume_computed_candidate(
        &mut self,
        vehicle: VehicleHandle,
        update_sequence: u32,
        state: VehicleState,
        tick: u64,
        next_eligibility: Option<crate::ConflictEligibilityState>,
        scratch: &CandidateScratch,
        stable_passage: crate::ConflictPassageOccurrenceLocator,
        passage_range: ConflictPassageRange,
        gate_kind: GateCandidateKind,
        waiting_zone: Option<laneflow_static_contract::WaitingZoneOrdinal>,
        priority: Option<i32>,
        preflight_no_grant: Option<ConflictNoGrantReason>,
        cells: CellsSegment,
        downstream: DownstreamSegment,
    ) -> Result<(), StepError> {
        let eligibility = next_eligibility.ok_or(StepError::ConflictInvariantViolation)?;
        let gate_hop = passage_range.admission_gate_hop();
        let mut preflight_no_grant = preflight_no_grant;
        let (cells_start, cells_end) = match cells {
            CellsSegment::Materialized => {
                // R1：cell 工作区生命周期对齐融合原语——进入本候选的 F1
                // 之前清空（不得只在一拍开始时清一次）。
                self.workspace.conflict_cell_work.clear();
                self.reserve_conflict_cell_work(passage_range.passage_count() as usize)?;
                // 内容对拍：cell 工作区终态与融合一致（当前候选的 cells），
                // 缓冲长度只属当前候选、不跨候选/跨拍累积。
                self.workspace
                    .conflict_cell_work
                    .extend_from_slice(&scratch.cells);
                let cells_start = self.workspace.conflict_candidate_cells.len();
                self.reserve_conflict_candidate_cells(scratch.cells.len())?;
                self.workspace
                    .conflict_candidate_cells
                    .extend_from_slice(&scratch.cells);
                (cells_start, self.workspace.conflict_candidate_cells.len())
            }
            CellsSegment::Failed(error) => {
                self.workspace.conflict_cell_work.clear();
                self.reserve_conflict_cell_work(passage_range.passage_count() as usize)?;
                return Err(error);
            }
            CellsSegment::Unmaterialized => {
                // 任务局部暂存不足：协调器以同领域原语整段补算（F1/F2/
                // downstream/候选 push 一体，含 motion plan/eligibility 重写，
                // 值与已写报告一致）。
                let gate = EvaluatedGate {
                    anchor: ConflictRouteAnchor {
                        route: passage_range.route(),
                        maneuver_occurrence_index: passage_range.maneuver_occurrence_index(),
                        hop: gate_hop,
                    },
                    passage: Some(stable_passage),
                    range: crate::kernel::tables::ConflictGateRange {
                        start: passage_range.first_conflict_occurrence_index(),
                        len: passage_range.passage_count(),
                    },
                    kind: gate_kind,
                    waiting_zone,
                };
                return self.prepare_resource_candidate(state, update_sequence, tick, gate);
            }
        };
        // R1：downstream 工作区在进入 downstream 分支之前清空（含 preflight
        // 跳过路径），与融合 prepare_resource_candidate 在进入 downstream
        // 前 clear 对齐——缓冲内容只属当前候选。
        self.workspace.conflict_downstream_work.clear();
        let (downstream_start, downstream_end, downstream_target) = match downstream {
            DownstreamSegment::SkippedPreflight => {
                let len = self.workspace.conflict_candidate_downstream.len();
                (len, len, None)
            }
            DownstreamSegment::PreFailed(DownstreamEvalError::NoGrant) => {
                // A4/A5：折入 preflight，不公开错误；空 downstream 区间。
                // F4 前结束，无 F4 义务（不得补预留）。
                preflight_no_grant = Some(map_acquire_error(ConflictAcquireError::NoGrant(
                    ConflictResourceNoGrant::DownstreamStorageBoundary,
                ))?);
                let len = self.workspace.conflict_candidate_downstream.len();
                (len, len, None)
            }
            DownstreamSegment::PreFailed(DownstreamEvalError::Invariant) => {
                return Err(StepError::ConflictInvariantViolation);
            }
            DownstreamSegment::Obligated { raw_capacity, fill } => {
                // R2：F4 义务先兑现（与融合同位同序）——真实增长失败/注入
                // 先于 F4 后填充检查错误公开；随后消费填充结果。
                self.reserve_conflict_downstream_work(raw_capacity)?;
                match fill {
                    Ok(target) => {
                        self.workspace
                            .conflict_downstream_work
                            .extend_from_slice(&scratch.claims);
                        let downstream_start = self.workspace.conflict_candidate_downstream.len();
                        self.reserve_conflict_downstream_pool(scratch.claims.len())?;
                        self.workspace
                            .conflict_candidate_downstream
                            .extend_from_slice(&scratch.claims);
                        (
                            downstream_start,
                            self.workspace.conflict_candidate_downstream.len(),
                            Some(target),
                        )
                    }
                    Err(DownstreamFillError::Invariant) => {
                        return Err(StepError::ConflictInvariantViolation);
                    }
                }
            }
            DownstreamSegment::Unmaterialized => {
                // 任务局部 claims 暂存不足：协调器同原语补算（F4 在内部；
                // 工作区已在分支前清空），随后原位 F3b 预留与接纳。
                match self.prepare_candidate_downstream(state, passage_range, gate_hop) {
                    Ok(target) => {
                        let downstream_start = self.workspace.conflict_candidate_downstream.len();
                        reserve(
                            &mut self.workspace.conflict_candidate_downstream,
                            self.workspace.conflict_downstream_work.len(),
                        )?;
                        self.workspace
                            .conflict_candidate_downstream
                            .extend_from_slice(&self.workspace.conflict_downstream_work);
                        (
                            downstream_start,
                            self.workspace.conflict_candidate_downstream.len(),
                            Some(target),
                        )
                    }
                    Err(ConflictAcquireError::NoGrant(reason)) => {
                        preflight_no_grant =
                            Some(map_acquire_error(ConflictAcquireError::NoGrant(reason))?);
                        let len = self.workspace.conflict_candidate_downstream.len();
                        (len, len, None)
                    }
                    Err(ConflictAcquireError::InvalidBundle | ConflictAcquireError::Capacity) => {
                        return Err(StepError::ConflictInvariantViolation);
                    }
                    Err(ConflictAcquireError::ScratchAllocFailed) => {
                        return Err(StepError::ConflictScratchAllocFailed);
                    }
                }
            }
        };
        let key = ConflictCandidateOrderKey::new(
            gate_kind,
            priority,
            eligibility.first_eligible_tick(),
            state
                .waiting_membership
                .map(|member| member.admission_sequence),
            update_sequence,
        );
        let anchor = ConflictRouteAnchor {
            route: passage_range.route(),
            maneuver_occurrence_index: passage_range.maneuver_occurrence_index(),
            hop: gate_hop,
        };
        let follower_min_gap_mm = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(state.profile)
            .ok_or(StepError::ConflictInvariantViolation)?
            .min_gap_mm();
        self.workspace.conflict_candidates.push(ConflictCandidate {
            vehicle,
            vehicle_update_sequence: update_sequence,
            key,
            anchor,
            passage: Some(stable_passage),
            passage_range: Some(passage_range),
            cells_start,
            cells_end,
            downstream_start,
            downstream_end,
            downstream_target,
            follower_min_gap_mm,
            waiting_zone,
            preflight_no_grant,
        });
        Ok(())
    }

    /// §2 #7/#11：horizon/preview 在门距早退之前已算出，无论报告形态都须
    /// 按 Active 紧凑位原位落缓存（与融合写点一致）。
    pub(super) fn apply_conflict_cache_updates(
        &mut self,
        vehicle: VehicleHandle,
        cache_index: usize,
        cache: &CacheUpdates,
    ) {
        if cache.horizon.is_none() && cache.preview.is_none() && cache.basis.is_none() {
            return;
        }
        if let Some(entry) = self
            .workspace
            .motion_cache
            .get_mut(cache_index)
            .filter(|entry| entry.vehicle == vehicle)
        {
            if let Some(horizon) = cache.horizon {
                entry.horizon = Some(horizon);
            }
            if let Some(preview) = cache.preview {
                entry.set_preview(&mut self.workspace.motion_previews, preview);
            }
            if let Some(basis) = cache.basis {
                entry.basis_index = crate::kernel::tick::store_motion_payload(
                    &mut self.workspace.motion_bases,
                    basis,
                );
            }
        }
    }

    /// F1 位：cell 工作区真实预留（与融合同位同序）。注入仅在真实必要
    /// 增长（additional > capacity - len）时触发（R4），失败统一映射
    /// ConflictScratchAllocFailed。
    pub(super) fn reserve_conflict_cell_work(
        &mut self,
        additional: usize,
    ) -> Result<(), StepError> {
        #[cfg(test)]
        if conflict_reserve_probe(
            ConflictReserveSite::CellWork,
            additional,
            self.workspace.conflict_cell_work.len(),
            self.workspace.conflict_cell_work.capacity(),
            conflict_injection::cell_work_reserve_injected(self.binding.world_id),
        ) {
            return Err(StepError::ConflictScratchAllocFailed);
        }
        reserve(&mut self.workspace.conflict_cell_work, additional)
    }

    /// F2 位：candidate_cells 真实预留（注入同 F1 的增长门控语义）。
    pub(super) fn reserve_conflict_candidate_cells(
        &mut self,
        additional: usize,
    ) -> Result<(), StepError> {
        #[cfg(test)]
        if conflict_reserve_probe(
            ConflictReserveSite::CandidateCells,
            additional,
            self.workspace.conflict_candidate_cells.len(),
            self.workspace.conflict_candidate_cells.capacity(),
            conflict_injection::cells_reserve_injected(self.binding.world_id),
        ) {
            return Err(StepError::ConflictScratchAllocFailed);
        }
        reserve(&mut self.workspace.conflict_candidate_cells, additional)
    }

    /// F4 位：downstream 工作区真实预留（注入同 F1 的增长门控语义）。
    pub(super) fn reserve_conflict_downstream_work(
        &mut self,
        additional: usize,
    ) -> Result<(), StepError> {
        #[cfg(test)]
        if conflict_reserve_probe(
            ConflictReserveSite::DownstreamWork,
            additional,
            self.workspace.conflict_downstream_work.len(),
            self.workspace.conflict_downstream_work.capacity(),
            conflict_injection::downstream_work_reserve_injected(self.binding.world_id),
        ) {
            return Err(StepError::ConflictScratchAllocFailed);
        }
        reserve(&mut self.workspace.conflict_downstream_work, additional)
    }

    /// F3b 位：candidate_downstream 真实预留（注入同 F1 的增长门控语义）。
    pub(super) fn reserve_conflict_downstream_pool(
        &mut self,
        additional: usize,
    ) -> Result<(), StepError> {
        #[cfg(test)]
        if conflict_reserve_probe(
            ConflictReserveSite::DownstreamPool,
            additional,
            self.workspace.conflict_candidate_downstream.len(),
            self.workspace.conflict_candidate_downstream.capacity(),
            conflict_injection::downstream_pool_reserve_injected(self.binding.world_id),
        ) {
            return Err(StepError::ConflictScratchAllocFailed);
        }
        reserve(
            &mut self.workspace.conflict_candidate_downstream,
            additional,
        )
    }
}

/// 并行消费一段报告的载荷统计：要追加的完整预览、基础载荷与 staged 决定数，
/// 以及各自首个值（预留后的占位填充，随即被并行段覆盖）。
#[derive(Clone, Copy, Default)]
pub(crate) struct ConsumeStat {
    pub(super) previews: usize,
    pub(super) bases: usize,
    pub(super) decisions: usize,
    pub(super) first_preview: Option<crate::kernel::tick::MotionPreview>,
    pub(super) first_basis: Option<crate::kernel::tick::MotionBasis>,
    pub(super) first_decision: Option<crate::ConflictDecision>,
}

impl ConsumeStat {
    /// 记入一个槽位；`row_matches` 为该槽缓存行仍属本车。
    pub(super) fn note(
        &mut self,
        slot: &crate::kernel::execution::DispatchSlot<CandidateReport>,
        row_matches: bool,
    ) {
        use crate::kernel::execution::DispatchSlot;
        let DispatchSlot::Done(Ok(report)) = slot else {
            return;
        };
        let cache = match report {
            CandidateReport::None { cache, .. }
            | CandidateReport::Staged { cache, .. }
            | CandidateReport::Failed { cache, .. } => Some(cache),
            CandidateReport::Resource { resource, .. } => Some(&resource.cache),
            CandidateReport::Spent(_) => None,
        };
        if let Some(cache) = cache
            && row_matches
        {
            if let Some(preview) = cache.preview {
                self.previews += 1;
                self.first_preview.get_or_insert(preview);
            }
            if let Some(basis) = cache.basis {
                self.bases += 1;
                self.first_basis.get_or_insert(basis);
            }
        }
        if let CandidateReport::Staged { decision, .. } = report {
            self.decisions += 1;
            self.first_decision.get_or_insert(*decision);
        }
    }
}

/// 并行消费返回给协调器的命中清单与各段资源候选统计。
pub(crate) struct ConsumedHits<'r> {
    pub(super) hits: std::sync::MutexGuard<'r, Vec<u32>>,
    pub(super) parts: usize,
    pub(super) span: usize,
    /// 第 `part` 段的命中位于 `hits[part * span..][..found[part]]`。
    pub(super) found: [usize; CONSUME_MAX_PARTS],
    pub(super) resources: [ResourcePartStat; CONSUME_MAX_PARTS],
}

/// 一段命中的资源候选追加统计；`simple` 为假表示该段有命中不能并行追加。
#[derive(Clone, Copy)]
pub(super) struct ResourcePartStat {
    pub(super) simple: bool,
    pub(super) candidates: usize,
    pub(super) cells: usize,
    pub(super) claims: usize,
    pub(super) cell_work: usize,
    pub(super) downstream_work: usize,
    pub(super) first_candidate: Option<ConflictCandidate>,
    pub(super) first_cell: Option<crate::ConflictPassageAddress>,
    pub(super) first_claim: Option<crate::DownstreamInterval>,
}

impl Default for ResourcePartStat {
    fn default() -> Self {
        Self {
            simple: true,
            candidates: 0,
            cells: 0,
            claims: 0,
            cell_work: 0,
            downstream_work: 0,
            first_candidate: None,
            first_cell: None,
            first_claim: None,
        }
    }
}

impl ResourcePartStat {
    pub(super) fn add(&mut self, shape: Option<ResourceShape>) {
        let Some(shape) = shape else {
            self.simple = false;
            return;
        };
        self.candidates += 1;
        self.cells += shape.cells;
        self.claims += shape.claims;
        self.cell_work = self.cell_work.max(shape.cell_work);
        self.downstream_work = self.downstream_work.max(shape.downstream_work);
        self.first_candidate.get_or_insert(shape.candidate);
        if let Some(cell) = shape.first_cell {
            self.first_cell.get_or_insert(cell);
        }
        if let Some(claim) = shape.first_claim {
            self.first_claim.get_or_insert(claim);
        }
    }
}
