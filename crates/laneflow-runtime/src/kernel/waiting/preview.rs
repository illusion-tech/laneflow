#[cfg(test)]
use super::*;
use crate::kernel::conflict_tick::GateInvariant;
use crate::kernel::tick::PreviewError;

/// P2 活动数低于该阈值时不走向量分发，由协调器内联融合求值同一原语；只决定
/// 本阶段谁执行，不改变语义、首错位置或输出。初版保守值：机制测量（合成
/// multi-gate 场景、每车预览 ~185ns）显示分发净收益的交叉区下沿约一千
/// 活动，取 1_024 的保守一侧；待 #707 城市证据收敛后再校准。测试小场景
/// 用 `force_preview_dispatch` 覆盖（cfg(test)）。
const WAITING_PREVIEW_DISPATCH_MIN_ACTIVE: usize = 1_024;

/// 每辆活动车至多产生一行输入。连上界都不够分发时，跳过输入表的预留与填充。
pub(super) fn preview_dispatch_possible(active: usize) -> bool {
    #[cfg(test)]
    if preview_dispatch_forced() {
        return true;
    }
    active >= WAITING_PREVIEW_DISPATCH_MIN_ACTIVE
}

/// 少于此行数时 P2 发现与消费保持串行；两遍分发的固定开销大于收益。
/// 测试构建取 1，让多线程 fixture 都走并行路径并与串行参考比对。
#[cfg(not(test))]
pub(super) const PREVIEW_PARALLEL_CONSUME_ROWS: usize = 4_096;
#[cfg(test)]
pub(super) const PREVIEW_PARALLEL_CONSUME_ROWS: usize = 1;

/// P2 并行发现与消费的段数上限；段统计与输出切片都放在栈上。
pub(super) const PREVIEW_MAX_PARTS: usize = 128;

/// 按 live 顺序并行收集 Active 输入：先分段计数，再写进前缀和切开的互斥区间。
/// 遇到身份失败时与串行相同地截断，并把错误留给调用方在兑现前缀后返回。
fn discover_preview_inputs_parallel(
    view: crate::kernel::phase::StepReadView<'_>,
    execution: &crate::kernel::execution::ExecutionResources,
    inputs: &mut Vec<(crate::VehicleHandle, usize)>,
) -> Option<PreviewError> {
    let live = &view.committed.live_order;
    let vehicles = &view.committed.vehicles;
    let count = live.len();
    let parts = execution
        .dispatch_threads()
        .saturating_mul(4)
        .min(PREVIEW_MAX_PARTS)
        .min(count)
        .max(1);
    let span = count.div_ceil(parts).max(1);
    // (Active 数, 是否遇到身份失败)
    let mut stats = [(0_usize, false); PREVIEW_MAX_PARTS];
    execution.for_each_part(&mut stats[..parts], 1, |part, stat| {
        let start = (part * span).min(count);
        let end = (start + span).min(count);
        for vehicle in &live[start..end] {
            match vehicles.status(*vehicle) {
                None => {
                    stat[0].1 = true;
                    return;
                }
                Some(crate::VehicleStatus::Active) => stat[0].0 += 1,
                Some(_) => {}
            }
        }
    });
    let used = stats[..parts]
        .iter()
        .position(|stat| stat.1)
        .map_or(parts, |part| part + 1);
    let total: usize = stats[..used].iter().map(|stat| stat.0).sum();
    // 预留在调用方完成（上界为 Active 数），这里不会再分配。
    inputs.resize(total, (crate::VehicleHandle::new(0, 0), 0));
    let mut rest: &mut [(crate::VehicleHandle, usize)] = inputs;
    let mut work: [Option<&mut [(crate::VehicleHandle, usize)]>; PREVIEW_MAX_PARTS] =
        std::array::from_fn(|_| None);
    for (slot, stat) in work.iter_mut().zip(&stats[..used]) {
        let (part, tail) = std::mem::take(&mut rest).split_at_mut(stat.0);
        *slot = Some(part);
        rest = tail;
    }
    execution.for_each_part(&mut work[..used], 1, |part, output| {
        let Some(output) = output[0].as_mut() else {
            return;
        };
        let start = (part * span).min(count);
        let end = (start + span).min(count);
        let mut at = 0;
        for (sequence, vehicle) in live[start..end].iter().copied().enumerate() {
            match vehicles.status(vehicle) {
                None => return,
                Some(crate::VehicleStatus::Active) => {
                    output[at] = (vehicle, start + sequence);
                    at += 1;
                }
                Some(_) => {}
            }
        }
    });
    stats[..parts]
        .iter()
        .any(|stat| stat.1)
        .then_some(PreviewError::Invariant(GateInvariant::Waiting))
}

/// 并行预览消费一段的统计：首个不合格槽及其错误、要存的基础与预览、全部预览，
/// 以及首个载荷值（预留后的占位填充，随即被并行段覆盖）。
#[derive(Clone, Copy)]
struct PreviewPartStat {
    bad: Option<(usize, PreviewError)>,
    bases: usize,
    stored_previews: usize,
    previews: usize,
    first_basis: Option<crate::kernel::tick::MotionBasis>,
    first_preview: Option<crate::kernel::tick::MotionPreview>,
}

impl PreviewPartStat {
    const EMPTY: Self = Self {
        bad: None,
        bases: 0,
        stored_previews: 0,
        previews: 0,
        first_basis: None,
        first_preview: None,
    };

    /// 记入一个已完成槽：`basis` 已按 `cache_limit` 过滤，`preview` 是槽引用的预览。
    fn note(
        &mut self,
        index: usize,
        cache_limit: usize,
        basis: Option<crate::kernel::tick::MotionBasis>,
        preview: Option<crate::kernel::tick::MotionPreview>,
    ) {
        if let Some(basis) = basis {
            self.bases += 1;
            self.first_basis.get_or_insert(basis);
        }
        if let Some(preview) = preview {
            self.previews += 1;
            self.stored_previews += usize::from(index < cache_limit);
            self.first_preview.get_or_insert(preview);
        }
    }
}

/// P2 已完成的预览报告：发现序输入行、各槽结果、按块存放的基础与预览载荷及块大小。
#[derive(Clone, Copy)]
struct PreviewReports<'a> {
    inputs: &'a [(crate::VehicleHandle, usize)],
    slots:
        &'a [crate::kernel::execution::DispatchSlot<crate::kernel::tick::WaitingPreviewResult>],
    bases: &'a [Vec<crate::kernel::tick::MotionBasis>],
    payloads: &'a [Vec<crate::kernel::tick::MotionPreview>],
    chunk_size: usize,
}

/// 预览规范消费回写的同拍表：运动缓存、下一状态、运动基础与运动预览。
struct PreviewTables<'a> {
    motion_cache: &'a mut Vec<crate::kernel::tick::MotionCacheEntry>,
    next_states: &'a mut Vec<(usize, crate::kernel::vehicle_store::MotionValue)>,
    motion_bases: &'a mut Vec<crate::kernel::tick::MotionBasis>,
    motion_previews: &'a mut Vec<crate::kernel::tick::MotionPreview>,
}

/// 一辆车在本拍预览暂存中的位置：车辆、更新序号与运动缓存下标。
#[derive(Clone, Copy)]
struct PreviewRow {
    vehicle: crate::VehicleHandle,
    update_sequence: usize,
    cache_index: usize,
}

/// P2 并行规范消费：分段找首个未完成或出错的槽并清点各段的稀疏载荷，
/// 再并行写稠密的同拍缓存行、基础/预览载荷与 `next_states`；各段载荷按段序
/// 前缀和定位，下标与串行逐槽按序追加相同。
/// 结果与串行逐槽 `stage_waiting_preview` 完全相同；载荷预留失败或下标越界返回 `None`。
#[inline(never)]
fn consume_waiting_previews_parallel(
    execution: &crate::kernel::execution::ExecutionResources,
    reports: PreviewReports<'_>,
    cache_limit: usize,
    tables: PreviewTables<'_>,
    motion_cache_spare: &mut Vec<crate::kernel::tick::MotionCacheEntry>,
    chunk_stats: Option<&[Option<PreviewPartStat>]>,
) -> Option<Result<(), crate::StepError>> {
    let PreviewReports {
        inputs,
        slots,
        bases,
        payloads,
        chunk_size,
    } = reports;
    let PreviewTables {
        motion_cache,
        next_states,
        motion_bases,
        motion_previews,
    } = tables;
    use crate::kernel::execution::DispatchSlot;
    use crate::kernel::tick::{MotionBasis, MotionCacheEntry, MotionPreview};
    use crate::kernel::vehicle_store::MotionValue;
    let count = inputs.len().min(slots.len());
    // 分派各块已统计好且块数不超上限时按块分段，省去单独一遍统计分派。
    let precomputed = chunk_stats.filter(|stats| {
        count.div_ceil(chunk_size) <= stats.len().min(PREVIEW_MAX_PARTS)
            && stats[..count.div_ceil(chunk_size)]
                .iter()
                .all(Option::is_some)
    });
    let (parts, span) = match precomputed {
        Some(_) => (count.div_ceil(chunk_size), chunk_size),
        None => {
            let parts = execution
                .dispatch_threads()
                .saturating_mul(4)
                .min(PREVIEW_MAX_PARTS)
                .min(count)
                .max(1);
            (parts, count.div_ceil(parts).max(1))
        }
    };
    let basis_of = |index: usize, entry: &crate::kernel::tick::WaitingPreviewSlot| {
        if index >= cache_limit {
            return None;
        }
        entry
            .basis_index
            .and_then(|position| bases[index / chunk_size].get(position.get() as usize - 1))
            .copied()
    };
    let preview_of = |index: usize, entry: &crate::kernel::tick::WaitingPreviewSlot| {
        entry
            .preview_index
            .and_then(|position| payloads[index / chunk_size].get(position.get() as usize - 1))
            .copied()
    };
    let mut stats = [PreviewPartStat::EMPTY; PREVIEW_MAX_PARTS];
    match precomputed {
        Some(chunk_stats) => {
            for (stat, chunk) in stats[..parts].iter_mut().zip(chunk_stats) {
                *stat = chunk.unwrap_or(PreviewPartStat::EMPTY);
            }
        }
        None => execution.for_each_part(&mut stats[..parts], 1, |part, stat| {
            let stat = &mut stat[0];
            let start = (part * span).min(count);
            let end = (start + span).min(count);
            for (index, slot) in slots[start..end].iter().enumerate() {
                let index = start + index;
                match slot {
                    DispatchSlot::Done(Ok(entry)) => {
                        stat.note(
                            index,
                            cache_limit,
                            basis_of(index, entry),
                            preview_of(index, entry),
                        );
                    }
                    DispatchSlot::Done(Err(error)) => {
                        stat.bad = Some((index, *error));
                        return;
                    }
                    DispatchSlot::Pending | DispatchSlot::Skipped => {
                        stat.bad = Some((index, PreviewError::Invariant(GateInvariant::Waiting)));
                        return;
                    }
                }
            }
        }),
    }
    let bad_part = stats[..parts].iter().position(|stat| stat.bad.is_some());
    let first_bad = bad_part.and_then(|part| stats[part].bad);
    let used = bad_part.map_or(parts, |part| part + 1);
    let limit = first_bad.map_or(count, |(index, _)| index);
    let dense = limit.min(cache_limit);
    let used_stats = &stats[..used];
    let total_bases: usize = used_stats.iter().map(|stat| stat.bases).sum();
    let total_stored: usize = used_stats.iter().map(|stat| stat.stored_previews).sum();
    let total_previews: usize = used_stats.iter().map(|stat| stat.previews).sum();
    let bases_from = motion_bases.len();
    let previews_from = motion_previews.len();
    let next_from = next_states.len();
    // 载荷下标从 1 起须容于 u32；稀疏载荷是可选暂存，预留失败交回串行消费。
    let fits = |from: usize, total: usize| {
        from.checked_add(total)
            .is_some_and(|last| u32::try_from(last).is_ok())
    };
    if !fits(bases_from, total_bases)
        || !fits(previews_from, total_stored)
        || motion_bases.try_reserve(total_bases).is_err()
        || motion_previews.try_reserve(total_stored).is_err()
        || next_states.try_reserve(total_previews).is_err()
    {
        return None;
    }
    // 缓存容量即 `cache_limit`，稠密行不会超过它，不再分配。稠密行随后全部
    // 由并行段覆盖：备用缓冲留有足够旧行且容量够时换入，只截短、补齐不足部分，
    // 不再整表补占位行。
    let filler = MotionCacheEntry {
        vehicle: crate::VehicleHandle::new(0, 0),
        update_sequence: 0,
        gate_reachable: None,
        horizon: None,
        preview_index: None,
        basis_index: None,
    };
    if motion_cache_spare.len() > motion_cache.len() && motion_cache_spare.capacity() >= dense {
        std::mem::swap(motion_cache, motion_cache_spare);
    }
    motion_cache.truncate(dense);
    motion_cache.resize(dense, filler);
    // 测试构建先填哨兵行，并行段之后检查每一行都被覆盖。
    #[cfg(test)]
    let sentinel = crate::VehicleHandle::new(u32::MAX, u32::MAX);
    #[cfg(test)]
    motion_cache.fill(MotionCacheEntry {
        vehicle: sentinel,
        ..filler
    });
    if let Some(filler) = used_stats.iter().find_map(|stat| stat.first_basis) {
        motion_bases.resize(bases_from + total_bases, filler);
    }
    if let Some(filler) = used_stats.iter().find_map(|stat| stat.first_preview) {
        motion_previews.resize(previews_from + total_stored, filler);
        next_states.resize(next_from + total_previews, (0, filler.next));
    }
    {
        type PartOutput<'a> = (
            &'a mut [MotionCacheEntry],
            &'a mut [MotionBasis],
            &'a mut [MotionPreview],
            &'a mut [(usize, MotionValue)],
            (usize, usize),
        );
        let mut cache_rest: &mut [MotionCacheEntry] = motion_cache;
        let mut bases_rest: &mut [MotionBasis] = &mut motion_bases[bases_from..];
        let mut previews_rest: &mut [MotionPreview] = &mut motion_previews[previews_from..];
        let mut next_rest: &mut [(usize, MotionValue)] = &mut next_states[next_from..];
        let mut basis_at = bases_from;
        let mut preview_at = previews_from;
        let mut work: [Option<PartOutput<'_>>; PREVIEW_MAX_PARTS] = std::array::from_fn(|_| None);
        for (slot, stat) in work.iter_mut().zip(used_stats) {
            let take = span.min(cache_rest.len());
            let (cache, cache_tail) = std::mem::take(&mut cache_rest).split_at_mut(take);
            let (part_bases, bases_tail) = std::mem::take(&mut bases_rest).split_at_mut(stat.bases);
            let (part_previews, previews_tail) =
                std::mem::take(&mut previews_rest).split_at_mut(stat.stored_previews);
            let (part_next, next_tail) = std::mem::take(&mut next_rest).split_at_mut(stat.previews);
            *slot = Some((
                cache,
                part_bases,
                part_previews,
                part_next,
                (basis_at, preview_at),
            ));
            cache_rest = cache_tail;
            bases_rest = bases_tail;
            previews_rest = previews_tail;
            next_rest = next_tail;
            basis_at += stat.bases;
            preview_at += stat.stored_previews;
        }
        execution.for_each_part(&mut work[..used], 1, |part, output| {
            let Some((cache, part_bases, part_previews, part_next, (basis_at, preview_at))) =
                output[0].as_mut()
            else {
                return;
            };
            let start = (part * span).min(limit);
            let end = (start + span).min(limit);
            let (mut bases_done, mut stored_done, mut previews_done) = (0, 0, 0);
            for index in start..end {
                let DispatchSlot::Done(Ok(entry)) = &slots[index] else {
                    return;
                };
                let (vehicle, update_sequence) = inputs[index];
                let mut basis_index = None;
                if let Some(basis) = basis_of(index, entry) {
                    part_bases[bases_done] = basis;
                    bases_done += 1;
                    basis_index = std::num::NonZeroU32::new(
                        u32::try_from(*basis_at + bases_done).expect("basis index fits u32"),
                    );
                }
                let mut preview_index = None;
                if let Some(preview) = preview_of(index, entry) {
                    if index < cache_limit {
                        part_previews[stored_done] = preview;
                        stored_done += 1;
                        preview_index = std::num::NonZeroU32::new(
                            u32::try_from(*preview_at + stored_done)
                                .expect("preview index fits u32"),
                        );
                    }
                    part_next[previews_done] = (update_sequence, preview.next);
                    previews_done += 1;
                }
                if let Some(row) = cache.get_mut(index - part * span) {
                    *row = MotionCacheEntry {
                        vehicle,
                        update_sequence,
                        gate_reachable: entry.gate_reachable,
                        horizon: entry.horizon,
                        preview_index,
                        basis_index,
                    };
                }
            }
        });
    }
    #[cfg(test)]
    assert!(
        motion_cache.iter().all(|entry| entry.vehicle != sentinel),
        "并行预览消费必须覆盖每一行稠密运动缓存"
    );
    Some(match first_bad {
        Some((_, error)) => Err(error.into()),
        None => Ok(()),
    })
}

/// 规范消费一个已完成预览：按现行 staging 规则写 `motion_cache`（受
/// `cache_limit` 容量降级约束）与 `next_states`（仅预览存在时写入）。
fn stage_waiting_preview(
    motion_cache: &mut Vec<crate::kernel::tick::MotionCacheEntry>,
    motion_previews: &mut Vec<crate::kernel::tick::MotionPreview>,
    next_states: &mut Vec<(usize, crate::kernel::vehicle_store::MotionValue)>,
    row: PreviewRow,
    cache_limit: usize,
    entry: &crate::kernel::tick::WaitingPreviewEntry,
) {
    let PreviewRow {
        vehicle,
        update_sequence,
        cache_index,
    } = row;
    if cache_index < cache_limit {
        motion_cache.push(crate::kernel::tick::MotionCacheEntry {
            vehicle,
            update_sequence,
            gate_reachable: entry.gate_reachable,
            horizon: entry.horizon,
            preview_index: entry.preview.and_then(|preview| {
                crate::kernel::tick::store_motion_payload(motion_previews, preview)
            }),
            basis_index: entry.basis_index,
        });
    }
    if let Some(next) = entry.preview.map(|preview| preview.next) {
        next_states.push((update_sequence, next));
    }
}

/// 融合路径：在 live 序上逐车交错求值同一原语并就地规范消费（身份检查 →
/// Active 过滤 → 预览 → staging），不物化输入表；与改动前串行第一遍逐字节
/// 同序，首错位置一致。worker=1、小工作集与一切可选暂存预留失败都走这里。
pub(super) fn prepare_waiting_previews_fused(
    workspace: &mut crate::kernel::state::TickWorkspace,
    view: crate::kernel::phase::StepReadView<'_>,
    delta_s: f32,
    cache_limit: usize,
) -> Result<(), crate::StepError> {
    #[cfg(test)]
    let _fused_loop = preview_stage::begin(preview_stage::FUSED_LOOP);
    let mut cache_index = 0;
    for (update_sequence, vehicle) in view.committed.live_order.iter().copied().enumerate() {
        let status = view
            .committed
            .vehicles
            .status(vehicle)
            .ok_or(crate::StepError::WaitingInvariantViolation)?;
        if status != crate::VehicleStatus::Active {
            continue;
        }
        let entry = view.waiting_preview_entry_with_basis(
            vehicle,
            update_sequence,
            delta_s,
            cache_index < cache_limit,
            Some(&mut workspace.motion_bases),
        )?;
        stage_waiting_preview(
            &mut workspace.motion_cache,
            &mut workspace.motion_previews,
            &mut workspace.next_states,
            PreviewRow {
                vehicle,
                update_sequence,
                cache_index,
            },
            cache_limit,
            &entry,
        );
        cache_index += 1;
    }
    Ok(())
}

/// 分发路径：输入发现循环先对输入表做 checked 预留（上限 live 长度），失败
/// 退回流式融合（不新增领域错误）；发现中遇身份错误停止收集更晚输入，把该
/// 错误记为待规范消费的终止位置——已收集前缀照常分发，协调器按序消费
/// （更早预览错误先返回），前缀全部成功后才公开该身份错误。如此首错与
/// 串行逐车交错一致：位置早于终止位置的义务先于该身份错误。小工作集同样
/// 退回流式融合。任务独占连续输出槽位、只读共享视图计算；首错之前出现
/// `Pending`/`Skipped` 属完成前沿不变量违例。
pub(super) fn prepare_waiting_previews_dispatched(
    workspace: &mut crate::kernel::state::TickWorkspace,
    view: crate::kernel::phase::StepReadView<'_>,
    execution: &crate::kernel::execution::ExecutionResources,
    delta_s: f32,
    cache_limit: usize,
) -> Result<(), crate::StepError> {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let inputs = &mut workspace.waiting_preview_inputs;
    inputs.clear();
    #[cfg(test)]
    let input_injected = preview_input_reserve_injected_failure();
    #[cfg(not(test))]
    let input_injected = false;
    // 上界用 Active 投影而非 live 长度：Completed 车辆会累积在 live_order，
    // 输入表只收 Active 配对，按 live 预留会在车辆完成时反复再分配。
    if inputs.try_reserve(view.derived.active_order.len()).is_err() || input_injected {
        // 输入表预留失败（冷态或增长）：退回同一领域原语的流式融合。
        #[cfg(test)]
        count_preview_path(|counts| {
            counts.slot_fallback += 1;
            counts.fused += 1;
        });
        #[cfg(feature = "execution-evidence")]
        crate::kernel::execution_evidence::route(
            crate::kernel::execution_evidence::Phase::WaitingPreview,
            crate::kernel::execution_evidence::Route::ScratchFallback,
        );
        return prepare_waiting_previews_fused(workspace, view, delta_s, cache_limit);
    }
    #[cfg(test)]
    let _discover = preview_stage::begin(preview_stage::PREAMBLE);
    let mut pending_identity_error = None;
    if execution.coordinator_parallel()
        && view.committed.live_order.len() >= PREVIEW_PARALLEL_CONSUME_ROWS
    {
        pending_identity_error =
            execution.install(|| discover_preview_inputs_parallel(view, execution, inputs));
    } else {
        for (sequence, vehicle) in view.committed.live_order.iter().copied().enumerate() {
            let Some(status) = view.committed.vehicles.status(vehicle) else {
                // 身份失败：更晚输入不再收集；先兑现已收集前缀的更早义务。
                pending_identity_error = Some(PreviewError::Invariant(GateInvariant::Waiting));
                break;
            };
            if status != crate::VehicleStatus::Active {
                continue;
            }
            inputs.push((vehicle, sequence));
        }
    }
    #[cfg(test)]
    drop(_discover);
    let workload = inputs.len();
    #[cfg(test)]
    let forced = preview_dispatch_forced();
    #[cfg(not(test))]
    let forced = false;
    if workload < WAITING_PREVIEW_DISPATCH_MIN_ACTIVE && !(forced && workload > 0) {
        #[cfg(test)]
        count_preview_path(|counts| counts.fused += 1);
        #[cfg(feature = "execution-evidence")]
        crate::kernel::execution_evidence::route(
            crate::kernel::execution_evidence::Phase::WaitingPreview,
            crate::kernel::execution_evidence::fused(true, workload),
        );
        return prepare_waiting_previews_fused(workspace, view, delta_s, cache_limit);
    }
    #[cfg(test)]
    count_preview_path(|counts| counts.dispatched += 1);
    let slots = &mut workspace.waiting_preview_slots;
    slots.clear();
    #[cfg(test)]
    let reserve_injected = preview_slot_reserve_injected_failure();
    #[cfg(not(test))]
    let reserve_injected = false;
    if slots.try_reserve(workload).is_err() || reserve_injected {
        // 可选并行暂存预留失败：退回同一领域原语的融合求值，不新增领域错误。
        #[cfg(test)]
        count_preview_path(|counts| counts.slot_fallback += 1);
        #[cfg(feature = "execution-evidence")]
        crate::kernel::execution_evidence::route(
            crate::kernel::execution_evidence::Phase::WaitingPreview,
            crate::kernel::execution_evidence::Route::ScratchFallback,
        );
        return prepare_waiting_previews_fused(workspace, view, delta_s, cache_limit);
    }
    slots.resize(workload, crate::kernel::execution::DispatchSlot::Pending);
    // 块数取线程数倍数与活动数的较小者，块数可多于线程数以便均衡；语义中立。
    // 单车预览代价不均，倍数 2 时块少、末块拖尾明显（探针中分发段约为理想值两倍）；
    // 倍数 8 让票据认领摊平长块。cfg(test) 探针可扫描倍数以粒度证据调整。
    #[cfg(test)]
    let multiplier = preview_chunk_multiplier();
    #[cfg(not(test))]
    let multiplier = 8;
    let chunk_count = execution
        .dispatch_threads()
        .saturating_mul(multiplier)
        .clamp(1, workload);
    let chunk_size = workload.div_ceil(chunk_count).max(1);
    let bases = &mut workspace.waiting_preview_bases;
    if bases
        .try_reserve(chunk_count.saturating_sub(bases.len()))
        .is_err()
    {
        #[cfg(test)]
        count_preview_path(|counts| counts.slot_fallback += 1);
        #[cfg(feature = "execution-evidence")]
        crate::kernel::execution_evidence::route(
            crate::kernel::execution_evidence::Phase::WaitingPreview,
            crate::kernel::execution_evidence::Route::ScratchFallback,
        );
        return prepare_waiting_previews_fused(workspace, view, delta_s, cache_limit);
    }
    if bases.len() < chunk_count {
        bases.resize_with(chunk_count, Vec::new);
    }
    for bases in bases.iter_mut() {
        bases.clear();
    }
    // 完整预览按块暂存，每块预留块长：块内追加不再分配，预留失败退回融合求值。
    let payloads = &mut workspace.waiting_preview_payloads;
    if payloads
        .try_reserve(chunk_count.saturating_sub(payloads.len()))
        .is_err()
    {
        #[cfg(test)]
        count_preview_path(|counts| counts.slot_fallback += 1);
        #[cfg(feature = "execution-evidence")]
        crate::kernel::execution_evidence::route(
            crate::kernel::execution_evidence::Phase::WaitingPreview,
            crate::kernel::execution_evidence::Route::ScratchFallback,
        );
        return prepare_waiting_previews_fused(workspace, view, delta_s, cache_limit);
    }
    if payloads.len() < chunk_count {
        payloads.resize_with(chunk_count, Vec::new);
    }
    let reserved = payloads.iter_mut().all(|previews| {
        previews.clear();
        previews.try_reserve(chunk_size).is_ok()
    });
    if !reserved {
        #[cfg(test)]
        count_preview_path(|counts| counts.slot_fallback += 1);
        #[cfg(feature = "execution-evidence")]
        crate::kernel::execution_evidence::route(
            crate::kernel::execution_evidence::Phase::WaitingPreview,
            crate::kernel::execution_evidence::Route::ScratchFallback,
        );
        return prepare_waiting_previews_fused(workspace, view, delta_s, cache_limit);
    }
    #[cfg(feature = "execution-evidence")]
    crate::kernel::execution_evidence::route(
        crate::kernel::execution_evidence::Phase::WaitingPreview,
        crate::kernel::execution_evidence::Route::Dispatched,
    );
    let first_error = AtomicUsize::new(usize::MAX);
    // 块级诊断记录槽：与输出块对齐，每块一个 u64 nanos，任务独占写入
    // （无竞争、无共享锁）；仅在诊断启用时分配，热态非诊断构建零成本。
    #[cfg(test)]
    let chunk_records = preview_stage::enabled().then(|| {
        (0..chunk_count)
            .map(|_| std::sync::atomic::AtomicU64::new(0))
            .collect::<Vec<_>>()
    });
    let input_pairs = &workspace.waiting_preview_inputs;
    // 各块算完后顺带统计并行消费的分段载荷与首个不合格槽；未执行的块保持
    // `None`，消费时退回单独统计。
    let chunk_stats: [std::sync::Mutex<Option<PreviewPartStat>>; PREVIEW_MAX_PARTS] =
        std::array::from_fn(|_| std::sync::Mutex::new(None));
    let compute = |chunk_view: crate::kernel::phase::StepReadView<'_>,
                   start: usize,
                   chunk: &mut [crate::kernel::execution::DispatchSlot<
        crate::kernel::tick::WaitingPreviewResult,
    >],
                   (bases, previews): (
        &mut Vec<crate::kernel::tick::MotionBasis>,
        &mut Vec<crate::kernel::tick::MotionPreview>,
    )| {
        // 计时无条件开启；是否记录由协调器创建的 chunk_records 决定（普通
        // Option 捕获，跨线程一致）。不能用线程本地 ENABLE 作门——辅助
        // 线程读不到协调器的开关，会漏记（审阅阻断二的同类陷阱）。
        #[cfg(test)]
        let chunk_started = std::time::Instant::now();
        for (offset, slot) in chunk.iter_mut().enumerate() {
            let index = start + offset;
            let (vehicle, update_sequence) = input_pairs[index];
            match chunk_view.waiting_preview_entry_with_basis(
                vehicle,
                update_sequence,
                delta_s,
                index < cache_limit,
                Some(&mut *bases),
            ) {
                Ok(entry) => {
                    // 块长预留保证追加不分配也不失败；保存失败按不变量违例处理，
                    // 不静默丢掉下一状态。
                    let preview_index = match entry.preview {
                        Some(preview) => {
                            match crate::kernel::tick::store_motion_payload(previews, preview) {
                                Some(position) => Some(position),
                                None => {
                                    first_error.fetch_min(index, Ordering::Relaxed);
                                    *slot = crate::kernel::execution::DispatchSlot::Done(Err(
                                        PreviewError::Invariant(GateInvariant::Waiting),
                                    ));
                                    break;
                                }
                            }
                        }
                        None => None,
                    };
                    *slot = crate::kernel::execution::DispatchSlot::Done(Ok(
                        crate::kernel::tick::WaitingPreviewSlot {
                            gate_reachable: entry.gate_reachable,
                            horizon: entry.horizon,
                            preview_index,
                            basis_index: entry.basis_index,
                        },
                    ));
                }
                Err(error) => {
                    first_error.fetch_min(index, Ordering::Relaxed);
                    *slot = crate::kernel::execution::DispatchSlot::Done(Err(error));
                    break;
                }
            }
        }
        if let Some(cell) = chunk_stats.get(start / chunk_size) {
            let mut stat = PreviewPartStat::EMPTY;
            for (offset, slot) in chunk.iter().enumerate() {
                let index = start + offset;
                match slot {
                    crate::kernel::execution::DispatchSlot::Done(Ok(entry)) => stat.note(
                        index,
                        cache_limit,
                        entry
                            .basis_index
                            .filter(|_| index < cache_limit)
                            .and_then(|position| bases.get(position.get() as usize - 1))
                            .copied(),
                        entry
                            .preview_index
                            .and_then(|position| previews.get(position.get() as usize - 1))
                            .copied(),
                    ),
                    crate::kernel::execution::DispatchSlot::Done(Err(error)) => {
                        stat.bad = Some((index, *error));
                        break;
                    }
                    _ => {
                        stat.bad = Some((index, PreviewError::Invariant(GateInvariant::Waiting)));
                        break;
                    }
                }
            }
            *cell
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(stat);
        }
        #[cfg(test)]
        if let (started, Some(records)) = (chunk_started, &chunk_records) {
            // 每执行块恰好写一条记录；块计算远超 0ns，0 视作未记录。
            records[start / chunk_size].store(
                started.elapsed().as_nanos().max(1) as u64,
                Ordering::Relaxed,
            );
        }
    };
    #[cfg(test)]
    let _dispatch_scope = preview_stage::begin(preview_stage::DISPATCH_SCOPE);
    let work = slots
        .chunks_mut(chunk_size)
        .zip(
            bases[..chunk_count]
                .iter_mut()
                .zip(workspace.waiting_preview_payloads[..chunk_count].iter_mut()),
        )
        .enumerate()
        .map(|(index, item)| (index * chunk_size, item));
    let dispatch_stats = execution.try_for_each_work(view, work, &first_error, compute);
    #[cfg(test)]
    drop(_dispatch_scope);
    #[cfg(test)]
    if let Some(records) = &chunk_records {
        let mut recorded = 0_u128;
        let mut total = 0_u128;
        let mut longest = 0_u128;
        for record in records {
            let nanos = u128::from(record.load(Ordering::Relaxed));
            if nanos > 0 {
                recorded += 1;
                total += nanos;
                longest = longest.max(nanos);
            }
        }
        assert_eq!(
            recorded, dispatch_stats.dispatched_chunks as u128,
            "每执行块恰好一条块级诊断记录"
        );
        preview_stage::note_chunk_batch(total, longest);
    }
    #[cfg(test)]
    crate::kernel::execution::note_last_dispatch_stats(dispatch_stats);
    #[cfg(not(test))]
    let _ = dispatch_stats;
    #[cfg(test)]
    if let Some(position) = preview_slot_gap_position()
        && let Some(slot) = slots.get_mut(position)
    {
        // 完成前沿不变量注入：首错之前出现未计算槽位，协调器须检出而非成功。
        *slot = crate::kernel::execution::DispatchSlot::Pending;
    }
    #[cfg(test)]
    let _consume = preview_stage::begin(preview_stage::CONSUME);
    let chunk_stats = chunk_stats.map(|cell| {
        cell.into_inner()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    });
    // 测试注入在分派后改动了槽位时，分派中的统计已过时。
    #[cfg(test)]
    let chunk_stats_valid = preview_slot_gap_position().is_none();
    #[cfg(not(test))]
    let chunk_stats_valid = true;
    let parallel = if workload >= PREVIEW_PARALLEL_CONSUME_ROWS && execution.coordinator_parallel()
    {
        let inputs = &workspace.waiting_preview_inputs;
        let slots = &*slots;
        let bases = &bases[..chunk_count];
        let payloads = &workspace.waiting_preview_payloads[..chunk_count];
        let motion_cache = &mut workspace.motion_cache;
        let motion_cache_spare = &mut workspace.motion_cache_spare;
        let next_states = &mut workspace.next_states;
        let motion_bases = &mut workspace.motion_bases;
        let motion_previews = &mut workspace.motion_previews;
        execution.install(|| {
            consume_waiting_previews_parallel(
                execution,
                PreviewReports {
                    inputs,
                    slots,
                    bases,
                    payloads,
                    chunk_size,
                },
                cache_limit,
                PreviewTables {
                    motion_cache,
                    next_states,
                    motion_bases,
                    motion_previews,
                },
                motion_cache_spare,
                chunk_stats_valid.then_some(&chunk_stats[..]),
            )
        })
    } else {
        None
    };
    if let Some(result) = parallel {
        result?;
    } else {
        consume_waiting_previews_serial(
            PreviewReports {
                inputs: &workspace.waiting_preview_inputs,
                slots,
                bases,
                payloads: &workspace.waiting_preview_payloads,
                chunk_size,
            },
            cache_limit,
            PreviewTables {
                motion_cache: &mut workspace.motion_cache,
                next_states: &mut workspace.next_states,
                motion_bases: &mut workspace.motion_bases,
                motion_previews: &mut workspace.motion_previews,
            },
        )?;
    }
    // 前缀全部成功才公开发现阶段记录的身份终止错误；更早预览错误已在上文返回。
    if let Some(error) = pending_identity_error {
        return Err(error.into());
    }
    for bases in bases.iter_mut() {
        bases.clear();
    }
    for previews in &mut workspace.waiting_preview_payloads {
        previews.clear();
    }
    Ok(())
}

/// 串行规范消费：逐槽按序暂存，首个未完成或出错的槽返回。
fn consume_waiting_previews_serial(
    reports: PreviewReports<'_>,
    cache_limit: usize,
    tables: PreviewTables<'_>,
) -> Result<(), crate::StepError> {
    let PreviewReports {
        inputs,
        slots,
        bases,
        payloads,
        chunk_size,
    } = reports;
    let PreviewTables {
        motion_cache,
        next_states,
        motion_bases,
        motion_previews,
    } = tables;
    for (cache_index, ((vehicle, update_sequence), slot)) in
        inputs.iter().zip(slots.iter()).enumerate()
    {
        match slot {
            crate::kernel::execution::DispatchSlot::Done(Ok(slot)) => {
                let chunk = cache_index / chunk_size;
                let entry = crate::kernel::tick::WaitingPreviewEntry {
                    gate_reachable: slot.gate_reachable,
                    horizon: slot.horizon,
                    preview: slot
                        .preview_index
                        .and_then(|index| payloads[chunk].get(index.get() as usize - 1))
                        .copied(),
                    basis_index: slot
                        .basis_index
                        .and_then(|index| bases[chunk].get(index.get() as usize - 1))
                        .copied()
                        .filter(|_| cache_index < cache_limit)
                        .and_then(|basis| {
                            crate::kernel::tick::store_motion_payload(motion_bases, basis)
                        }),
                };
                stage_waiting_preview(
                    motion_cache,
                    motion_previews,
                    next_states,
                    PreviewRow {
                        vehicle: *vehicle,
                        update_sequence: *update_sequence,
                        cache_index,
                    },
                    cache_limit,
                    &entry,
                );
            }
            crate::kernel::execution::DispatchSlot::Done(Err(error)) => return Err((*error).into()),
            crate::kernel::execution::DispatchSlot::Pending
            | crate::kernel::execution::DispatchSlot::Skipped => {
                return Err(crate::StepError::WaitingInvariantViolation);
            }
        }
    }
    Ok(())
}
