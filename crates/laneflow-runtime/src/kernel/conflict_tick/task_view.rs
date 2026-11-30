use super::decision::{
    ConflictCandidate, ConflictDecisionOutcome, ConflictNoGrantReason, ConflictRouteAnchor,
    EvaluatedGate, application_stop_barrier, cached_gate_reachability, evaluate_gate_hop,
    gate_may_be_reached,
};
use super::schedule::ConflictMotionPlan;
#[cfg(test)]
use super::*;
use super::{gate_boundary, map_acquire_error, map_yield, no_grant_rank};
use crate::kernel::conflict::{ConflictAcquireError, ConflictCandidateOrderKey};
use crate::kernel::tables::distance_to_occurrence_progress;
use crate::{
    ConflictPassageRange, ConflictResourceNoGrant, DownstreamRoutePoint, GateCandidateKind,
    ParkingBinding, RouteHandle, StepError, VehicleHandle, VehicleState, VehicleStatus,
};
use laneflow_static_network::BoundedDistance;

// ---------------------------------------------------------------------------
// #706 增量 D：P3 候选字段多段原语 + 真实分发。逐车计算在冻结视图上按
// 串行同序求值（多段报告，不抹平状态）；协调器按 live×gate 原序消费并
// 施加全部共享写入与真实预留（F1/F2/F3b/F4/staged 原位）。rebuild
// frontier 与 P4 acquire 保持协调器串行，一行不动。
// ---------------------------------------------------------------------------

/// P3 分发阈值：候选eligible 工作集低于该值时融合执行。10k 城市每拍约千个
/// 候选，按 1,024 会整拍串行求值（#707）。
pub(super) const CONFLICT_DISPATCH_MIN_ACTIVE: usize = 256;

/// 少于此 live 数时 P3 输入发现保持串行；两遍分发的固定开销大于收益。
/// 测试构建取 1，让多线程 fixture 都走并行路径并与串行参考比对。
#[cfg(not(test))]
pub(super) const CONFLICT_PARALLEL_DISCOVERY_ROWS: usize = 4_096;
#[cfg(test)]
pub(super) const CONFLICT_PARALLEL_DISCOVERY_ROWS: usize = 1;
/// 并行发现的段数上限；段统计与输出切片都放在栈上。
pub(super) const CONFLICT_DISCOVERY_MAX_PARTS: usize = 128;

/// P3 发现输入：车辆、live 序号、缓存位与拍初状态。
pub(super) type ConflictInput = (VehicleHandle, u32, usize, VehicleState);

/// 输入发现一段的输出：入选数、本段拾取区间、按缓存行扫描时段内首末 live
/// 序号，以及缓存行是否对不上。
#[derive(Default)]
pub(super) struct DiscoveryPart<'a> {
    pub(super) chosen: usize,
    pub(super) picks: &'a mut [u32],
    pub(super) bounds: Option<(usize, usize)>,
    pub(super) mismatch: bool,
}

/// P3 输入发现的并行版本：先按连续 live 段数 Active 数，再逐段筛选一遍记下入选，
/// 最后按前缀和切开输出并行写入。`cache_index` 等于该段之前的 Active 总数加段内
/// 序号，与串行循环（先递增 Active 位、再做 reservation 与可达性筛选）完全一致；
/// 段序即 live 序。`from_cache` 时若 P2 缓存完整覆盖 Active，改按缓存行分段，
/// 行号即 cache_index，省掉数 Active 的一遍。拾取缓冲预留失败返回 `false`，由
/// 调用方回退融合求值。
pub(super) fn discover_conflict_inputs_parallel(
    view: &ConflictTaskView<'_>,
    execution: &crate::kernel::execution::ExecutionResources,
    delta_s: f32,
    full_scan: bool,
    from_cache: bool,
    inputs: &mut Vec<ConflictInput>,
) -> Result<bool, StepError> {
    let live = &view.read.committed.live_order;
    u32::try_from(live.len()).map_err(|_| StepError::ConflictInvariantViolation)?;
    // P2 缓存按拍初 Active 顺序覆盖全部 Active 时，直接扫缓存行：行内已有句柄与
    // live 序号，行号即 cache_index，不再逐个回读 live 序与车辆目录数 Active。
    // 扫描时核对每行句柄与 live 序号严格递增，对不上就整体改走 live 序扫描。
    let cache = view.motion_cache;
    let from_cache = from_cache
        && !full_scan
        && !cache.is_empty()
        && cache.len() == view.read.derived.active_order.len();
    let count = if from_cache { cache.len() } else { live.len() };
    let parts = execution
        .dispatch_threads()
        .saturating_mul(4)
        .min(CONFLICT_DISCOVERY_MAX_PARTS)
        .min(count)
        .max(1);
    let span = count.div_ceil(parts).max(1);
    // 先用 reservation 与同拍缓存的可达位排除（绝大多数车辆在此止步），只为
    // 可能入选的车辆组装整车状态；入选结果与先组装后筛选相同。
    let select = |sequence: usize, cache_index: usize| -> bool {
        let vehicle = live[sequence];
        if view.conflict.reservation(vehicle).is_some() {
            return false;
        }
        let cached = if full_scan {
            Some(true)
        } else {
            cached_gate_reachability(view.motion_cache, vehicle, sequence, cache_index)
        };
        if cached == Some(false) {
            return false;
        }
        let Some(state) = view.read.vehicle_state(vehicle) else {
            return false;
        };
        state.status == VehicleStatus::Active
            && (cached.is_some() || gate_may_be_reached(view.read, &state, delta_s))
    };
    // 只读目录状态，不组装整车；与 `vehicle_state` 的身份与 Active 判断一致。
    let is_active = |sequence: usize| {
        view.read.committed.vehicles.status(live[sequence]) == Some(VehicleStatus::Active)
    };
    // 入选需要 cache_index：第一遍只数 Active，第二遍按前缀和数入选，第三遍写入。
    // 按缓存行扫描时行号就是 cache_index，省掉第一遍。
    let mut active_before = [0_usize; CONFLICT_DISCOVERY_MAX_PARTS];
    if from_cache {
        for (part, before) in active_before[..parts].iter_mut().enumerate() {
            *before = (part * span).min(count);
        }
    } else {
        let mut active = [0_usize; CONFLICT_DISCOVERY_MAX_PARTS];
        execution.for_each_part(&mut active[..parts], 1, |part, out| {
            let start = (part * span).min(count);
            let end = (start + span).min(count);
            out[0] = (start..end).filter(|&sequence| is_active(sequence)).count();
        });
        let mut running = 0;
        for part in 0..parts {
            active_before[part] = running;
            running += active[part];
        }
    }
    // 入选判断只做一遍：各段把入选的 (live 序号, cache_index) 写进本段在拾取
    // 缓冲中的互斥区间（段内入选数不超过段长），协调器再按前缀和切出输出，
    // 只为入选车辆组装状态。拾取缓冲随池跨拍保留容量；预留失败交回融合求值。
    let Some(mut picks) = execution.sparse_indices() else {
        return Ok(false);
    };
    let picks_len = count.saturating_mul(2);
    if picks.len() < picks_len {
        let additional = picks_len - picks.len();
        if picks.try_reserve(additional).is_err() {
            return Ok(false);
        }
        picks.resize(picks_len, 0);
    }
    let mut selected = [0_usize; CONFLICT_DISCOVERY_MAX_PARTS];
    {
        let mut rest: &mut [u32] = &mut picks[..picks_len];
        let mut work: [DiscoveryPart<'_>; CONFLICT_DISCOVERY_MAX_PARTS] =
            std::array::from_fn(|_| DiscoveryPart::default());
        for (part, slot) in work[..parts].iter_mut().enumerate() {
            let start = (part * span).min(count);
            let end = (start + span).min(count);
            let (head, tail) = std::mem::take(&mut rest).split_at_mut((end - start) * 2);
            slot.picks = head;
            rest = tail;
        }
        execution.for_each_part(&mut work[..parts], 1, |part, output| {
            let DiscoveryPart {
                chosen,
                picks,
                bounds,
                mismatch,
            } = &mut output[0];
            let start = (part * span).min(count);
            let end = (start + span).min(count);
            let mut cache_index = active_before[part];
            for row in start..end {
                let sequence = if from_cache {
                    let Some(entry) = cache.get(row) else {
                        *mismatch = true;
                        return;
                    };
                    let sequence = entry.update_sequence;
                    if live.get(sequence) != Some(&entry.vehicle)
                        || bounds.is_some_and(|(_, last)| sequence <= last)
                    {
                        *mismatch = true;
                        return;
                    }
                    *bounds = Some((bounds.map_or(sequence, |(first, _)| first), sequence));
                    sequence
                } else {
                    if !is_active(row) {
                        continue;
                    }
                    row
                };
                if select(sequence, cache_index) {
                    // live 序号已校验可放进 u32；cache_index 不超过它。
                    picks[*chosen * 2] = sequence as u32;
                    picks[*chosen * 2 + 1] = cache_index as u32;
                    *chosen += 1;
                }
                cache_index += 1;
            }
        });
        if from_cache {
            let mut last = None::<usize>;
            for part in &work[..parts] {
                if part.mismatch {
                    last = Some(usize::MAX);
                    break;
                }
                if let Some((first, end)) = part.bounds {
                    if last.is_some_and(|last| first <= last) {
                        last = Some(usize::MAX);
                        break;
                    }
                    last = Some(end);
                }
            }
            if last == Some(usize::MAX) {
                drop(picks);
                return discover_conflict_inputs_parallel(
                    view, execution, delta_s, full_scan, false, inputs,
                );
            }
        }
        for (out, part) in selected[..parts].iter_mut().zip(&work[..parts]) {
            *out = part.chosen;
        }
    }
    let total: usize = selected[..parts].iter().sum();
    let placeholder = inputs.first().copied();
    inputs.clear();
    let Some(fill) = placeholder.or_else(|| {
        let first = (0..live.len()).find(|&sequence| is_active(sequence))?;
        let state = view.read.vehicle_state(live[first])?;
        Some((live[first], 0, 0, state))
    }) else {
        return Ok(true);
    };
    // 预留由调用方按 Active 数完成；入选数不超过它，这里不会再分配。
    inputs.resize(total, fill);
    let picks = &picks[..picks_len];
    let mut rest: &mut [ConflictInput] = inputs;
    let mut work: [Option<&mut [ConflictInput]>; CONFLICT_DISCOVERY_MAX_PARTS] =
        std::array::from_fn(|_| None);
    for (slot, chosen) in work.iter_mut().zip(&selected[..parts]) {
        let (part, tail) = std::mem::take(&mut rest).split_at_mut(*chosen);
        *slot = Some(part);
        rest = tail;
    }
    execution.for_each_part(&mut work[..parts], 1, |part, output| {
        let Some(output) = output[0].as_mut() else {
            return;
        };
        let base = (part * span).min(count) * 2;
        for (at, row) in output.iter_mut().enumerate() {
            let sequence = picks[base + at * 2] as usize;
            let cache_index = picks[base + at * 2 + 1] as usize;
            let vehicle = live[sequence];
            // 入选时已组装过同一只读状态，这里必然存在。
            let state = view
                .read
                .vehicle_state(vehicle)
                .expect("selected conflict input has state");
            *row = (vehicle, sequence as u32, cache_index, state);
        }
    });
    Ok(true)
}

/// P3 冻结任务视图（D2 显式字段表）：
/// - `read`：拍初 C(T) 车辆/路线（共享静态路网编译表、policy、拍初信号）+
///   derived occupancy（leader_gap 只读）；
/// - `conflict`：三腿 ConflictRead（committed+derived+workspace）。discard_staged
///   后 reservation/owner 读的是拍初 committed 语义；`cell_workspace` 的
///   approach frontier 由协调器 rebuild 完成后冻结借出；
/// - `waiting_plans`/`waiting_plan_by_vehicle`：本拍 P2 规范结果；
/// - `motion_cache`：本拍 P2 结果（horizon/preview 复用证明）。
#[derive(Clone, Copy)]
pub(super) struct ConflictTaskView<'a> {
    pub(super) read: crate::kernel::phase::StepReadView<'a>,
    pub(super) conflict: crate::kernel::conflict::ConflictRead<'a>,
    pub(super) waiting_plans: &'a [crate::kernel::waiting::WaitingVehiclePlan],
    pub(super) waiting_plan_by_vehicle: &'a [Option<std::num::NonZeroU32>],
    pub(super) motion_cache: &'a [crate::kernel::tick::MotionCacheEntry],
    pub(super) motion_previews: &'a [crate::kernel::tick::MotionPreview],
}

/// P3 任务段暂存：cell 地址与 downstream 区间的可复用缓冲。任务从
/// 槽位回收上拍报告的 Vec 容量（协调器单写者语义见分发函数），稳态下
/// 消除每候选每拍的堆分配；容量随峰值保留、由 retained 计账。
#[derive(Clone, Default)]
pub(crate) struct CandidateScratch {
    pub(super) cells: Vec<crate::ConflictPassageAddress>,
    pub(super) claims: Vec<crate::DownstreamInterval>,
}

impl CandidateReport {
    /// W1 后缀回收：五个变体统一归一提取随行暂存。未消费的后缀报告
    /// （较早消费失败残留的 None/Staged/Failed）同样保留 backing，
    /// 不得在各回收点自维护不完整变体清单。
    /// 原位取出随行暂存，报告其余字段留待按引用消费。
    pub(super) fn take_scratch(&mut self) -> CandidateScratch {
        match self {
            CandidateReport::None { scratch, .. }
            | CandidateReport::Staged { scratch, .. }
            | CandidateReport::Failed { scratch, .. }
            | CandidateReport::Resource { scratch, .. }
            | CandidateReport::Spent(scratch) => core::mem::take(scratch),
        }
    }

    pub(super) fn into_scratch(self) -> CandidateScratch {
        match self {
            CandidateReport::None { scratch, .. }
            | CandidateReport::Staged { scratch, .. }
            | CandidateReport::Failed { scratch, .. }
            | CandidateReport::Resource { scratch, .. } => scratch,
            CandidateReport::Spent(scratch) => scratch,
        }
    }

    /// 测试计账：报告/残留内段 Vec 的 backing 峰值（capacity × size_of）。
    /// 五个变体全部计入（与 into_scratch 同款穷尽匹配）——失败后未消费
    /// 的 None/Staged/Failed 持有非空 backing 不再被计为零；消费后回收
    /// 不减少计账口径下的 backing——复用是容量语义，不是释放。
    #[cfg(any(test, feature = "execution-evidence"))]
    pub(crate) fn retained_logical_bytes(&self) -> usize {
        fn scratch_bytes(scratch: &CandidateScratch) -> usize {
            scratch
                .cells
                .capacity()
                .saturating_mul(core::mem::size_of::<crate::ConflictPassageAddress>())
                .saturating_add(
                    scratch
                        .claims
                        .capacity()
                        .saturating_mul(core::mem::size_of::<crate::DownstreamInterval>()),
                )
        }
        match self {
            CandidateReport::None { scratch, .. }
            | CandidateReport::Staged { scratch, .. }
            | CandidateReport::Failed { scratch, .. }
            | CandidateReport::Resource { scratch, .. } => scratch_bytes(scratch),
            CandidateReport::Spent(scratch) => scratch_bytes(scratch),
        }
    }
}

/// P3 多段报告（D3）：不得用单 None 或整车 Err 抹平状态。
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct CacheUpdates {
    /// §2 #7：horizon 在门距早退之前已算出，须落缓存。
    pub(super) horizon: Option<crate::kernel::occupancy::LeaderQueryHorizon>,
    /// §2 #11：preview 在 Gate 循环之前已算出，须落缓存。
    pub(super) preview: Option<crate::kernel::tick::MotionPreview>,
    /// 实际产生的基础输入随近门报告暂存，规范消费后移入独立稀疏载荷。
    pub(super) basis: Option<crate::kernel::tick::MotionBasis>,
}

#[derive(Clone)]
pub(crate) enum CandidateReport {
    /// 无候选（无 Gate/门距超 horizon/无资源 Deny 静默/扫描完）。
    /// cache = 已求出待落缓存的 horizon/preview。
    None {
        cache: CacheUpdates,
        scratch: CandidateScratch,
    },
    /// §2 #22：无资源门产出 staged 决定；reserve+push 在消费侧原位。
    Staged {
        cache: CacheUpdates,
        decision: crate::ConflictDecision,
        scratch: CandidateScratch,
    },
    /// 资源候选：resource 只描述结果状态与范围；物化值（cells/claims）
    /// 在随行 scratch 里，与业务状态同行至消费后由 Spent 统一回收——
    /// 存储复用与结果有效性不混淆。
    Resource {
        resource: CandidateResource,
        scratch: CandidateScratch,
    },
    /// 已消费的槽位：仅持有段暂存 backing 供下拍任务复用，非结果
    /// （完成前沿检查把它视同缺失/失效，不得当成功回报读）。
    Spent(CandidateScratch),
    /// 早段失败（compiled_route/profile/horizon/距离/waiting/preview/
    /// Gate 循环检查），无本车成功值义务；cache 同样须落盘。
    Failed {
        cache: CacheUpdates,
        error: StepError,
        scratch: CandidateScratch,
    },
}

#[derive(Clone)]
pub(crate) struct CandidateResource {
    /// §2 #7/#11：horizon/preview 在资源候选之前已算出，同样须落缓存。
    pub(super) cache: CacheUpdates,
    /// §3 #2：Err 路径亦落盘的 motion plan 写。
    pub(super) motion_plan: ConflictMotionPlan,
    /// §3 #6：eligibility 求值成功后写（纯 Waiting 空 range 与 #6 之前的
    /// CheckFailed 不写）。
    pub(super) next_eligibility: Option<crate::ConflictEligibilityState>,
    pub(super) stage: ResourceStage,
}

#[derive(Clone)]
pub(super) enum ResourceStage {
    /// §3 #4：纯 Waiting 空 range 候选（空 cells/downstream 区间）。
    PureWaitingEmpty {
        key: ConflictCandidateOrderKey,
        anchor: ConflictRouteAnchor,
        waiting_zone: Option<laneflow_static_contract::WaitingZoneOrdinal>,
    },
    /// 929-1008 之间的检查失败（passage/slice/range/class；eligibility
    /// 不可达错）。此时除 motion plan/eligibility 外无本车声明义务。
    CheckFailed(StepError),
    /// 1009 之后：cell/downstream 段分别求值的多段结果。
    Computed(ComputedResourceStage),
}

/// 资源候选 cell/downstream 段分别求值后的多段结果。
#[derive(Clone)]
pub(super) struct ComputedResourceStage {
    pub(super) stable_passage: crate::ConflictPassageOccurrenceLocator,
    pub(super) passage_range: ConflictPassageRange,
    pub(super) gate_kind: GateCandidateKind,
    pub(super) waiting_zone: Option<laneflow_static_contract::WaitingZoneOrdinal>,
    pub(super) priority: Option<i32>,
    pub(super) preflight_no_grant: Option<ConflictNoGrantReason>,
    pub(super) cells: CellsSegment,
    pub(super) downstream: DownstreamSegment,
}

/// 车辆状态及其在本拍冲突输入中的更新序号。
#[derive(Clone, Copy)]
pub(super) struct SequencedVehicleState {
    pub(super) state: VehicleState,
    pub(super) update_sequence: u32,
}

/// 逐个出现记录收集冲突字段时写入的三个累加位置。
pub(super) struct OccurrenceFieldSink<'a> {
    /// 本候选的冲突 cell 地址。
    pub(super) cells: &'a mut Vec<crate::ConflictPassageAddress>,
    /// 已见冲突流的最小优先级。
    pub(super) priority: &'a mut Option<i32>,
    /// 预检阶段确定的不授予原因。
    pub(super) preflight_no_grant: &'a mut Option<ConflictNoGrantReason>,
}

#[derive(Clone)]
pub(super) enum CellsSegment {
    /// 任务暂存物化成功（已 sort+dedup；值在随行 scratch.cells）。
    Materialized,
    /// 任务局部暂存不足 → 协调器同原语补算（不冒充领域分配失败）。
    Unmaterialized,
    /// 出现记录循环检查失败（F1 位之后、F2 之前）。
    Failed(StepError),
}

#[derive(Clone)]
pub(super) enum DownstreamSegment {
    /// preflight NoGrant：整体跳过（downstream_start==end，A4/A5）。F4 前。
    SkippedPreflight,
    /// F4 前检查结束：NoGrant 折入 preflight；Invariant 公开
    /// ConflictInvariantViolation。本候选无 F4 义务（不得补预留）。
    PreFailed(DownstreamEvalError),
    /// 前置计划检查全部成功：F4（downstream_work 真实预留）已是本候选
    /// 义务，raw_capacity 为真实需求；fill 为 F4 之后的填充结果（Ok 时
    /// 值在随行 scratch.claims）——消费者必须先完成 F4 再消费 fill
    /// （失败位置保真：F4 增长失败先于 F4 后填充检查失败公开）。
    Obligated {
        raw_capacity: usize,
        fill: Result<DownstreamRoutePoint, DownstreamFillError>,
    },
    /// 任务局部暂存不足 → 协调器同原语补算（不冒充领域分配失败）。
    Unmaterialized,
}

/// F4 之前的检查失败分类。
#[derive(Clone)]
pub(super) enum DownstreamEvalError {
    /// NoGrant(DownstreamStorageBoundary)：折入 preflight，不公开错误。
    NoGrant,
    /// InvalidBundle/Capacity → ConflictInvariantViolation。
    Invariant,
}

/// F4 之后的填充失败（derive 的路线下标/物理边/区间起终点检查）。
#[derive(Clone)]
pub(super) enum DownstreamFillError {
    Invariant,
}

/// 可并行追加的资源候选：候选的 cells/downstream 区间从 0 起，写入时
/// 平移到本段写入位置；`cell_work`/`downstream_work` 是串行路径在两个
/// 工作区上需要的容量。
#[derive(Clone, Copy)]
pub(super) struct ResourceShape {
    pub(super) candidate: ConflictCandidate,
    pub(super) cells: usize,
    pub(super) claims: usize,
    pub(super) cell_work: usize,
    pub(super) downstream_work: usize,
    pub(super) first_cell: Option<crate::ConflictPassageAddress>,
    pub(super) first_claim: Option<crate::DownstreamInterval>,
}

/// 按 `consume_candidate_resource` 的成功路径算出资源候选的追加形状；
/// 检查失败、段失败、补算段或会公开错误的报告返回 `None`。
pub(super) fn resource_shape(
    binding: &crate::kernel::state::WorldBindingState,
    vehicle: VehicleHandle,
    update_sequence: u32,
    state: VehicleState,
    report: &CandidateReport,
) -> Option<ResourceShape> {
    let CandidateReport::Resource { resource, scratch } = report else {
        return None;
    };
    match &resource.stage {
        ResourceStage::PureWaitingEmpty {
            key,
            anchor,
            waiting_zone,
        } => Some(ResourceShape {
            candidate: ConflictCandidate {
                vehicle,
                vehicle_update_sequence: update_sequence,
                key: *key,
                anchor: *anchor,
                passage: None,
                passage_range: None,
                cells_start: 0,
                cells_end: 0,
                downstream_start: 0,
                downstream_end: 0,
                downstream_target: None,
                follower_min_gap_mm: 0,
                waiting_zone: *waiting_zone,
                preflight_no_grant: None,
            },
            cells: 0,
            claims: 0,
            cell_work: 0,
            downstream_work: 0,
            first_cell: None,
            first_claim: None,
        }),
        ResourceStage::CheckFailed(_) => None,
        ResourceStage::Computed(ComputedResourceStage {
            stable_passage,
            passage_range,
            gate_kind,
            waiting_zone,
            priority,
            preflight_no_grant,
            cells,
            downstream,
        }) => {
            let eligibility = resource.next_eligibility?;
            if !matches!(cells, CellsSegment::Materialized) {
                return None;
            }
            let (preflight_no_grant, claims, downstream_work, downstream_target) = match downstream
            {
                DownstreamSegment::SkippedPreflight => (*preflight_no_grant, 0, 0, None),
                DownstreamSegment::PreFailed(DownstreamEvalError::NoGrant) => (
                    Some(
                        map_acquire_error(ConflictAcquireError::NoGrant(
                            ConflictResourceNoGrant::DownstreamStorageBoundary,
                        ))
                        .ok()?,
                    ),
                    0,
                    0,
                    None,
                ),
                DownstreamSegment::Obligated {
                    raw_capacity,
                    fill: Ok(target),
                } => (
                    *preflight_no_grant,
                    scratch.claims.len(),
                    (*raw_capacity).max(scratch.claims.len()),
                    Some(*target),
                ),
                DownstreamSegment::PreFailed(DownstreamEvalError::Invariant)
                | DownstreamSegment::Obligated { fill: Err(_), .. }
                | DownstreamSegment::Unmaterialized => return None,
            };
            let follower_min_gap_mm = binding
                .revision
                .traffic()
                .relations()
                .vehicle_profile(state.profile)?
                .min_gap_mm();
            let cells = scratch.cells.len();
            Some(ResourceShape {
                candidate: ConflictCandidate {
                    vehicle,
                    vehicle_update_sequence: update_sequence,
                    key: ConflictCandidateOrderKey::new(
                        *gate_kind,
                        *priority,
                        eligibility.first_eligible_tick(),
                        state
                            .waiting_membership
                            .map(|member| member.admission_sequence),
                        update_sequence,
                    ),
                    anchor: ConflictRouteAnchor {
                        route: passage_range.route(),
                        maneuver_occurrence_index: passage_range.maneuver_occurrence_index(),
                        hop: passage_range.admission_gate_hop(),
                    },
                    passage: Some(*stable_passage),
                    passage_range: Some(*passage_range),
                    cells_start: 0,
                    cells_end: cells,
                    downstream_start: 0,
                    downstream_end: claims,
                    downstream_target,
                    follower_min_gap_mm,
                    waiting_zone: *waiting_zone,
                    preflight_no_grant,
                },
                cells,
                claims,
                cell_work: (passage_range.passage_count() as usize).max(cells),
                downstream_work,
                first_cell: scratch.cells.first().copied(),
                first_claim: scratch.claims[..claims].first().copied(),
            })
        }
    }
}

impl ConflictTaskView<'_> {
    /// 共用领域段（#706 R3-3a）：单个冲突出现记录的 cell 字段求值——地址
    /// 收集、规则流解析与 priority 最小值归约、Protected 跳过让行间隙、
    /// yield targets 的 preflight NoGrant 折叠。融合（sink = workspace
    /// cell 工作区）与分发（sink = 任务暂存）只有这一份生产实现；
    /// 成功前缀不回滚由调用方缓冲语义保证。
    pub(super) fn collect_occurrence_fields(
        self,
        state: VehicleState,
        occurrence: crate::kernel::tables::ConflictPassageOccurrence,
        policy: laneflow_static_network::PolicyView<'_>,
        class: laneflow_static_contract::ParticipantClassOrdinal,
        kind: GateCandidateKind,
        sink: OccurrenceFieldSink<'_>,
    ) -> Result<(), StepError> {
        let OccurrenceFieldSink {
            cells: cell_sink,
            priority,
            preflight_no_grant,
        } = sink;
        cell_sink.push(occurrence.address());
        let stream = policy
            .stream(occurrence.stream, class)
            .ok_or(StepError::ConflictInvariantViolation)?;
        *priority = Some(priority.map_or(stream.priority(), |current: i32| {
            current.min(stream.priority())
        }));
        // Protected 候选仍解析规则并收集全部冲突资源，只跳过让行间隙求值。
        // 占用、预留、下游净空和运动安全继续走共同的仲裁路径。
        if kind == GateCandidateKind::Protected {
            return Ok(());
        }
        let (zone, targets) = policy
            .yield_targets(occurrence.stream, class, occurrence.passage_local_index)
            .ok_or(StepError::ConflictInvariantViolation)?;
        if zone != occurrence.zone {
            return Err(StepError::ConflictInvariantViolation);
        }
        let Some(gap_index) = stream.gap_profile_index() else {
            if !targets.is_empty() {
                return Err(StepError::ConflictInvariantViolation);
            }
            return Ok(());
        };
        let gap = *self
            .read
            .binding
            .policy_binding
            .gaps()
            .get(gap_index as usize)
            .ok_or(StepError::ConflictInvariantViolation)?;
        for target in targets {
            let address = crate::ConflictPassageAddress::new(
                occurrence.zone,
                target.stream(),
                target.passage_local_index(),
            );
            if let Some(reason) = map_yield(
                self.conflict
                    .evaluate_yield_target(
                        state.handle,
                        address,
                        self.read.committed.time_ms,
                        gap.required_lag_ms(),
                        gap.required_lead_ms(),
                    )
                    .ok_or(StepError::ConflictInvariantViolation)?,
            ) {
                *preflight_no_grant = Some(preflight_no_grant.map_or(reason, |current| {
                    if no_grant_rank(reason) < no_grant_rank(current) {
                        reason
                    } else {
                        current
                    }
                }));
            }
        }
        Ok(())
    }

    /// 共用领域段（#706 R3-3a）：downstream 前置计划检查（F4 之前）——
    /// 计划派生、需求距离、profile、leader gap、后续 Gate 边界、waiting
    /// 边界与停车锚点。Ok = F4 义务成立（调用方在原位兑现 F4）；Err(
    /// NoGrant) 折入 preflight；Err(Invariant) 公开领域不变量错。融合与
    /// 分发同一实现。
    pub(super) fn downstream_plan_prechecks(
        self,
        state: VehicleState,
        range: ConflictPassageRange,
        gate_hop: u32,
    ) -> Result<crate::kernel::world::ReservationDownstreamClaimPlan, DownstreamEvalError> {
        let plan = self
            .read
            .reservation_downstream_claim_plan(range, state.length_mm)
            .map_err(|error| match error {
                ConflictAcquireError::NoGrant(_) => DownstreamEvalError::NoGrant,
                _ => DownstreamEvalError::Invariant,
            })?;
        let compiled = self
            .read
            .compiled_route(state.route)
            .ok_or(DownstreamEvalError::Invariant)?;
        let target = plan.target();
        let required = match distance_to_occurrence_progress(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            state.route_edge_index as usize,
            state.progress_mm,
            target.route_edge_index() as usize,
            target.progress_mm(),
        ) {
            Some(BoundedDistance::Finite(value)) => value,
            Some(BoundedDistance::BeyondFinite) | None => {
                return Err(DownstreamEvalError::NoGrant);
            }
        };
        let profile = self
            .read
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(state.profile)
            .ok_or(DownstreamEvalError::Invariant)?;
        let leader_gap = self.read.derived.occupancy.leader_gap(
            state.handle,
            &compiled.edges,
            state.route_edge_index as usize,
            state.progress_mm,
            self.read
                .binding
                .revision
                .traffic()
                .lane_lengths_millimetres(),
            crate::kernel::occupancy::LeaderQueryHorizon::new(u32::MAX, u32::MAX),
        );
        if leader_gap.is_some_and(|gap| {
            gap < i64::from(required).saturating_add(i64::from(profile.min_gap_mm()))
        }) {
            return Err(DownstreamEvalError::NoGrant);
        }
        self.downstream_hard_bounds_allow(state, gate_hop, target)?;
        Ok(plan)
    }

    pub(super) fn downstream_hard_bounds_allow(
        self,
        state: VehicleState,
        gate_hop: u32,
        target: DownstreamRoutePoint,
    ) -> Result<(), DownstreamEvalError> {
        if let Some(waiting) = self
            .waiting_stop_for(&state)
            .map_err(|_| DownstreamEvalError::Invariant)?
            && waiting.hop > gate_hop
        {
            let boundary =
                gate_boundary(waiting.hop).map_err(|_| DownstreamEvalError::Invariant)?;
            if target > boundary {
                return Err(DownstreamEvalError::NoGrant);
            }
        }
        self.read
            .committed_downstream_bounds_allow(state, gate_hop, target)
    }
}

impl crate::kernel::phase::StepReadView<'_> {
    pub(super) fn committed_downstream_bounds_allow(
        self,
        state: VehicleState,
        gate_hop: u32,
        target: DownstreamRoutePoint,
    ) -> Result<(), DownstreamEvalError> {
        let compiled = self
            .compiled_route(state.route)
            .ok_or(DownstreamEvalError::Invariant)?;
        let next = compiled.gate_hops.partition_point(|hop| *hop <= gate_hop);
        if let Some(&next_gate) = compiled.gate_hops.get(next)
            && target > gate_boundary(next_gate).map_err(|_| DownstreamEvalError::Invariant)?
        {
            return Err(DownstreamEvalError::NoGrant);
        }
        if let Some(ParkingBinding::Reserved(reservation)) =
            self.committed.parking.binding(state.handle)
        {
            if reservation.route() != state.route {
                return Err(DownstreamEvalError::Invariant);
            }
            let Some((_, progress_mm)) = self.reservation_anchor(reservation) else {
                return Err(DownstreamEvalError::Invariant);
            };
            let Some(parking) = crate::DownstreamRoutePoint::new(
                reservation.entry_route_occurrence(),
                progress_mm,
                0,
            ) else {
                return Err(DownstreamEvalError::Invariant);
            };
            if target > parking {
                return Err(DownstreamEvalError::NoGrant);
            }
        }
        Ok(())
    }
}

impl ConflictTaskView<'_> {
    /// 共用领域段（#706 R3-3a）：downstream 区间填充（F4 之后）——路线
    /// 重取、derive 与容量复核。claims 为调用方缓冲（融合 = workspace
    /// downstream 工作区，分发 = 任务暂存）。
    pub(super) fn fill_downstream_claims(
        self,
        route: RouteHandle,
        plan: crate::kernel::conflict::DownstreamClaimPlan,
        claims: &mut Vec<crate::DownstreamInterval>,
        raw_capacity: usize,
    ) -> Result<(), DownstreamFillError> {
        let compiled = self
            .read
            .committed
            .routes
            .get(route.index() as usize)
            .filter(|slot| slot.generation == route.generation())
            .and_then(|slot| slot.compiled.as_ref())
            .ok_or(DownstreamFillError::Invariant)?;
        crate::kernel::conflict::derive_downstream_claims_from_plan(
            &compiled.edges,
            self.read
                .binding
                .revision
                .traffic()
                .lane_lengths_millimetres(),
            plan,
            claims,
        )
        .map_err(|_| DownstreamFillError::Invariant)?;
        if claims.capacity() < raw_capacity {
            return Err(DownstreamFillError::Invariant);
        }
        Ok(())
    }

    /// P3 逐车候选求值原语（任务/补算共用）：与
    /// StepWorkspace::evaluate_vehicle_gates + prepare_resource_candidate +
    /// prepare_candidate_downstream 的检查次序与错误变体逐行一致；
    /// 不写入任何共享状态，共享写与真实预留由协调器按原序施加。
    pub(super) fn evaluate_candidate(
        self,
        vehicle_state: SequencedVehicleState,
        _workload_index: usize,
        cache_index: usize,
        delta_s: f32,
        tick: u64,
        scratch: &mut CandidateScratch,
    ) -> CandidateReport {
        let SequencedVehicleState {
            state,
            update_sequence,
        } = vehicle_state;
        #[cfg(test)]
        if conflict_injection::nonfinite_injected(self.read.binding.world_id, _workload_index) {
            return CandidateReport::Failed {
                cache: CacheUpdates::default(),
                error: StepError::NonFiniteMotion,
                scratch: core::mem::take(scratch),
            };
        }
        let mut cache = CacheUpdates::default();
        // W1：早退失败同样带走本拍暂存（容量不丢）。
        let mut failed = |cache: CacheUpdates, error: StepError| CandidateReport::Failed {
            cache,
            error,
            scratch: core::mem::take(scratch),
        };
        let compiled = match self.read.compiled_route(state.route) {
            Some(compiled) => compiled,
            None => return failed(cache, StepError::ConflictInvariantViolation),
        };
        let first_possible_hop = if state.progress_mm == 0 && state.carry_um == 0 {
            state.route_edge_index.saturating_sub(1)
        } else {
            state.route_edge_index
        };
        let first_gate = compiled
            .gate_hops
            .partition_point(|hop| *hop < first_possible_hop);
        let Some(first_hop) = compiled.gate_hops.get(first_gate).copied() else {
            return CandidateReport::None {
                cache,
                scratch: core::mem::take(scratch),
            };
        };
        let profile = match self
            .read
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(state.profile)
        {
            Some(profile) => profile,
            None => return failed(cache, StepError::ConflictInvariantViolation),
        };
        let cached = self
            .motion_cache
            .get(cache_index)
            .copied()
            .filter(|entry| entry.vehicle == state.handle);
        let horizon = match cached.and_then(|entry| entry.horizon) {
            Some(horizon) => horizon,
            None => {
                match crate::kernel::tick::leader_query_horizon(state.speed_mm_s, profile, delta_s)
                {
                    Some(horizon) => horizon,
                    None => return failed(cache, StepError::NonFiniteMotion),
                }
            }
        };
        let distance = match crate::kernel::tables::distance_to_occurrence_start(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            state.route_edge_index as usize,
            state.progress_mm,
            first_hop as usize + 1,
        ) {
            Some(distance) => distance,
            None => return failed(cache, StepError::ConflictInvariantViolation),
        };
        let _gate_count = compiled.gate_hops.len();
        // §2 #7：horizon 在门距早退之前已算出，回报待落缓存。
        cache.horizon = Some(horizon);
        if !matches!(distance, BoundedDistance::Finite(mm) if mm <= horizon.front_query_mm) {
            return CandidateReport::None {
                cache,
                scratch: core::mem::take(scratch),
            };
        }
        let waiting_plan = self
            .waiting_plan_by_vehicle
            .get(state.handle.index() as usize)
            .copied()
            .flatten()
            .and_then(|index| self.waiting_plans.get(index.get() as usize - 1).copied())
            .filter(|plan| plan.vehicle == state.handle);
        let waiting_stop = match self.waiting_stop_for(&state) {
            Ok(stop) => stop,
            Err(error) => return failed(cache, error),
        };
        // R6-1 复审修：拍初已知资源停止目标进申请预览（合同 §3.1.1；与
        // 串行 evaluate_vehicle_gates 同一领域原语）。最近停止目标恰在本
        // 次待申请门上时，循环内按门排除重算一版。
        let tick_stop = match application_stop_barrier(
            self.read,
            &state,
            delta_s,
            compiled,
            profile,
            self.conflict,
            crate::kernel::tick::ResourceStopOverlay::default(),
        ) {
            Ok(barrier) => barrier,
            Err(error) => return failed(cache, error),
        };
        let tick_stop_hop = tick_stop.as_ref().map(|barrier| barrier.constraint.hop);
        let motion = match cached
            .and_then(|entry| entry.preview(self.motion_previews))
            .and_then(|preview| preview.with_waiting_stop(waiting_stop))
            .or_else(|| {
                self.read.preview_active_vehicle_with_basis_output(
                    state,
                    delta_s,
                    waiting_stop,
                    tick_stop,
                    Some(horizon),
                    Some(&mut cache.basis),
                )
            }) {
            Some(motion) => motion,
            None => return failed(cache, StepError::NonFiniteMotion),
        };
        // §2 #11：preview 在 Gate 循环之前已算出，回报待落缓存。
        cache.preview = Some(motion);
        let preview = motion.next;
        let mut gate_motion: Option<crate::kernel::tick::MotionPreview> = None;
        let dispatch_start = compiled
            .gate_hops
            .partition_point(|hop| *hop < first_possible_hop);
        for &gate_hop in &compiled.gate_hops[dispatch_start..] {
            if self.read.conflict_reservation(state.handle).is_some() {
                break;
            }
            let gate_edge = compiled.edges[gate_hop as usize];
            let gate_progress = self
                .read
                .binding
                .revision
                .traffic()
                .lane_lengths_millimetres()[gate_edge.index()];
            // R6-1：reaches 判定用「排除本门自身停止目标」的预览（同串行
            // 路径；最近停止目标不在本门时排除不改变结果）。
            if tick_stop_hop == Some(gate_hop) && gate_motion.is_none() {
                let barrier = match application_stop_barrier(
                    self.read,
                    &state,
                    delta_s,
                    compiled,
                    profile,
                    self.conflict,
                    crate::kernel::tick::ResourceStopOverlay {
                        exclude_stop_hop: Some(gate_hop),
                        ..Default::default()
                    },
                ) {
                    Ok(barrier) => barrier,
                    Err(error) => return failed(cache, error),
                };
                gate_motion = match self.read.preview_active_vehicle_with_basis_output(
                    state,
                    delta_s,
                    waiting_stop,
                    barrier,
                    Some(horizon),
                    Some(&mut cache.basis),
                ) {
                    Some(motion) => Some(motion),
                    None => return failed(cache, StepError::NonFiniteMotion),
                };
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
            let waiting_index = compiled
                .waiting
                .partition_point(|entry| entry.entry_hop < gate_hop);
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
            let gate = match evaluate_gate_hop(
                self.read,
                state,
                compiled,
                gate_hop,
                waiting,
                waiting_plan,
            ) {
                Ok(gate) => gate,
                Err(error) => return failed(cache, error),
            };
            if let Some(outcome) = gate.outcome {
                if waiting.is_none() && gate.range.len == 0 {
                    // §2 A7：无资源决定按最终运动范围输出；NotRequired 继续扫描。
                    if outcome == ConflictDecisionOutcome::NotRequired {
                        continue;
                    }
                    return CandidateReport::None {
                        cache,
                        scratch: core::mem::take(scratch),
                    };
                }
                return CandidateReport::Staged {
                    cache,
                    decision: crate::ConflictDecision {
                        vehicle: state.handle,
                        vehicle_update_sequence: update_sequence,
                        anchor: gate.anchor,
                        passage: gate.passage,
                        outcome,
                    },
                    scratch: core::mem::take(scratch),
                };
            }
            return self.prepare_resource_candidate_task(
                vehicle_state,
                tick,
                _workload_index,
                cache,
                scratch,
                EvaluatedGate {
                    anchor: gate.anchor,
                    passage: gate.passage,
                    range: gate.range,
                    kind: gate.kind.expect("outcome=None ⇒ Candidate"),
                    waiting_zone: gate.waiting_zone,
                },
            );
        }
        CandidateReport::None {
            cache,
            scratch: core::mem::take(scratch),
        }
    }

    /// prepare_resource_candidate 的任务版：多段报告（D3）。
    pub(super) fn prepare_resource_candidate_task(
        self,
        vehicle_state: SequencedVehicleState,
        tick: u64,
        workload_index: usize,
        cache: CacheUpdates,
        scratch: &mut CandidateScratch,
        gate: EvaluatedGate,
    ) -> CandidateReport {
        let SequencedVehicleState {
            state,
            update_sequence,
        } = vehicle_state;
        let EvaluatedGate {
            anchor,
            passage,
            range,
            kind,
            waiting_zone,
        } = gate;
        let gate_hop = anchor.hop;
        let motion_plan = ConflictMotionPlan {
            gate_hop,
            outcome: ConflictDecisionOutcome::NotEvaluated,
            grant_index: None,
        };
        // 早退报告同样带走本拍暂存（容量不丢）；随后路径不再调用本闭包，
        // &mut scratch 借用随最后调用点结束。
        let mut check_failed = |next_eligibility, error| CandidateReport::Resource {
            resource: CandidateResource {
                cache,
                motion_plan,
                next_eligibility,
                stage: ResourceStage::CheckFailed(error),
            },
            scratch: core::mem::take(scratch),
        };
        let stable_passage = if range.len != 0 {
            match passage {
                Some(passage) => passage,
                None => {
                    return check_failed(None, StepError::ConflictInvariantViolation);
                }
            }
        } else {
            // §3 #4：pure Waiting 空 range，空 cells/downstream 候选早退。
            let key = ConflictCandidateOrderKey::new(
                kind,
                None,
                tick,
                state
                    .waiting_membership
                    .map(|member| member.admission_sequence),
                update_sequence,
            );
            return CandidateReport::Resource {
                resource: CandidateResource {
                    cache,
                    motion_plan,
                    next_eligibility: None,
                    stage: ResourceStage::PureWaitingEmpty {
                        key,
                        anchor,
                        waiting_zone,
                    },
                },
                scratch: core::mem::take(scratch),
            };
        };
        let eligibility = match crate::ConflictEligibilityState::update(
            self.read
                .committed
                .conflict_eligibility
                .get(state.handle.index() as usize)
                .copied()
                .flatten(),
            stable_passage,
            true,
            tick,
        ) {
            Some(eligibility) => eligibility,
            None => return check_failed(None, StepError::ConflictInvariantViolation),
        };
        let passage_end = match range.start.checked_add(range.len) {
            Some(end) => end,
            None => return check_failed(Some(eligibility), StepError::ConflictInvariantViolation),
        };
        if compiled_conflicts_slice(
            self.read.compiled_route(state.route),
            range.start,
            passage_end,
        )
        .is_none()
        {
            return check_failed(Some(eligibility), StepError::ConflictInvariantViolation);
        }
        let passage_range = match ConflictPassageRange::new(
            state.route,
            anchor.maneuver_occurrence_index,
            gate_hop,
            range.start,
            range.len,
        ) {
            Some(range) => range,
            None => return check_failed(Some(eligibility), StepError::ConflictInvariantViolation),
        };
        let mut priority = None;
        let mut preflight_no_grant = None;
        let class = match self
            .read
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(state.profile)
        {
            Some(profile) => profile.class(),
            None => return check_failed(Some(eligibility), StepError::ConflictInvariantViolation),
        };
        // 出现记录循环：任务段暂存（跨拍复用槽位回收容量；不足 →
        // Unmaterialized，不冒充领域分配失败）。
        scratch.cells.clear();
        let cell_work = &mut scratch.cells;
        let cells: CellsSegment;
        'cells: {
            let policy = match self
                .read
                .binding
                .policy_binding
                .policy(&self.read.binding.revision)
            {
                Some(policy) => policy,
                None => {
                    cells = CellsSegment::Failed(StepError::ConflictInvariantViolation);
                    break 'cells;
                }
            };
            for occurrence_index in range.start..passage_end {
                #[cfg(test)]
                crate::kernel::conflict::count_conflict_work(|counts| counts.visited_passages += 1);
                let occurrence = match self
                    .read
                    .compiled_route(state.route)
                    .and_then(|compiled| compiled.conflicts.get(occurrence_index as usize))
                {
                    Some(occurrence) => *occurrence,
                    None => {
                        cells = CellsSegment::Failed(StepError::ConflictInvariantViolation);
                        break 'cells;
                    }
                };
                if cell_work.try_reserve(1).is_err() {
                    cells = CellsSegment::Unmaterialized;
                    break 'cells;
                }
                if let Err(error) = self.collect_occurrence_fields(
                    state,
                    occurrence,
                    policy,
                    class,
                    kind,
                    OccurrenceFieldSink {
                        cells: &mut *cell_work,
                        priority: &mut priority,
                        preflight_no_grant: &mut preflight_no_grant,
                    },
                ) {
                    cells = CellsSegment::Failed(error);
                    break 'cells;
                }
            }
            // 循环正常结束才到达这里：中途退出（Failed 检查失败 /
            // Unmaterialized 任务局部暂存不足）由 break 跳过本段，成功前缀
            // 不保留，协调器整体补算。
            cell_work.sort_unstable();
            cell_work.dedup();
            cells = CellsSegment::Materialized;
        }
        // downstream 段（A4/A5：preflight 有值即整体跳过）。
        let downstream = if preflight_no_grant.is_some() {
            DownstreamSegment::SkippedPreflight
        } else {
            self.prepare_candidate_downstream_task(
                state,
                passage_range,
                gate_hop,
                workload_index,
                scratch,
            )
        };
        CandidateReport::Resource {
            resource: CandidateResource {
                cache,
                motion_plan,
                next_eligibility: Some(eligibility),
                stage: ResourceStage::Computed(ComputedResourceStage {
                    stable_passage,
                    passage_range,
                    gate_kind: kind,
                    waiting_zone,
                    priority,
                    preflight_no_grant,
                    cells,
                    downstream,
                }),
            },
            scratch: core::mem::take(scratch),
        }
    }

    /// prepare_candidate_downstream 的任务版：F3/F4 预留留在协调器原位，
    /// 这里只做检查与 claims 求值（任务局部，容量不足 → Unmaterialized）。
    pub(super) fn prepare_candidate_downstream_task(
        self,
        state: VehicleState,
        range: ConflictPassageRange,
        gate_hop: u32,
        _workload_index: usize,
        scratch: &mut CandidateScratch,
    ) -> DownstreamSegment {
        #[cfg(test)]
        if conflict_injection::invariant_downstream_injected(
            self.read.binding.world_id,
            _workload_index,
        ) {
            return DownstreamSegment::PreFailed(DownstreamEvalError::Invariant);
        }

        let plan = match self.downstream_plan_prechecks(state, range, gate_hop) {
            Ok(plan) => plan,
            Err(error) => return DownstreamSegment::PreFailed(error),
        };
        // F4 义务已成立（共用前置检查成功）；F4 真实预留在协调器消费侧
        // 原位兑现，这里只做 F4 后的区间填充。claims 用任务段暂存。
        let raw_capacity = plan.raw_interval_capacity();
        scratch.claims.clear();
        let claims = &mut scratch.claims;
        if claims.try_reserve(raw_capacity).is_err() {
            return DownstreamSegment::Unmaterialized;
        }
        let fill = self
            .fill_downstream_claims(plan.route(), plan.plan, claims, raw_capacity)
            .map(|()| plan.target());
        DownstreamSegment::Obligated { raw_capacity, fill }
    }
}

pub(super) fn compiled_conflicts_slice(
    compiled: Option<&crate::kernel::tables::CompiledRoute>,
    start: u32,
    end: u32,
) -> Option<()> {
    compiled
        .and_then(|compiled| compiled.conflicts.get(start as usize..end as usize))
        .map(|_| ())
}

impl ConflictTaskView<'_> {
    /// waiting_stop_for 的冻结暂存视图版（与 tick.rs MotionTaskView 同义）。
    pub(super) fn waiting_stop_for(
        self,
        state: &VehicleState,
    ) -> Result<Option<crate::kernel::waiting::WaitingStopConstraint>, StepError> {
        let Some(plan) = self
            .waiting_plan_by_vehicle
            .get(state.handle.index() as usize)
            .copied()
            .flatten()
            .and_then(|index| self.waiting_plans.get(index.get() as usize - 1).copied())
            .filter(|plan| plan.vehicle == state.handle)
        else {
            return Ok(None);
        };
        let Some(stop_hop) = plan.stop_hop else {
            return Ok(None);
        };
        let compiled = self
            .read
            .compiled_route(state.route)
            .ok_or(StepError::WaitingInvariantViolation)?;
        let stop_index = usize::try_from(stop_hop)
            .ok()
            .and_then(|value| value.checked_add(1))
            .ok_or(StepError::WaitingInvariantViolation)?;
        let distance = crate::kernel::tables::distance_to_occurrence_start(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            state.route_edge_index as usize,
            state.progress_mm,
            stop_index,
        )
        .ok_or(StepError::WaitingInvariantViolation)?;
        Ok(Some(crate::kernel::waiting::WaitingStopConstraint {
            distance,
            hop: stop_hop,
        }))
    }
}
