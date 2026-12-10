use super::schedule::{ACQUIRE_PRECHECK_MAX_PARTS, ACQUIRE_PRECHECK_ROWS, StagedPassages};
#[cfg(test)]
use super::*;
use crate::kernel::conflict::ConflictCandidateOrderKey;
use crate::{
    ConflictPassageOccurrenceLocator, ConflictPassageRange, DownstreamRoutePoint,
    GateCandidateKind, GatePolicyDecision, RouteHandle, StepError, VehicleHandle, VehicleState,
};
use laneflow_static_contract::{VehicleProfileOrdinal, WaitingZoneOrdinal};
use laneflow_static_network::BoundedDistance;

pub(super) struct GateMotion {
    pub(super) handle: VehicleHandle,
    pub(super) route: RouteHandle,
    pub(super) profile: VehicleProfileOrdinal,
    pub(super) previous: crate::kernel::vehicle_store::MotionPosition,
    pub(super) next: crate::kernel::vehicle_store::MotionPosition,
}

/// 只排除本拍可证明到不了下一 Gate 的车辆；未知距离或运动域交还完整求值。
/// 与 Gate 求值保持相同的跨边零点回看；MotionReach 的余量覆盖亚毫米 carry。
pub(in crate::kernel) fn gate_may_be_reached(
    read: crate::kernel::phase::StepReadView<'_>,
    state: &VehicleState,
    delta_s: f32,
) -> bool {
    let Some(route) = read.compiled_route(state.route) else {
        return true;
    };
    gate_may_be_reached_on_route(
        read,
        route,
        state.into(),
        state.speed_mm_s,
        state.profile,
        delta_s,
    )
}

/// R6-1 复审修：申请预览的「仅停止目标」形态拍初资源停止——取
/// [`StepReadView::resource_stop_at`] 的 stop 通道同时作 constraint 与
/// stop（预览不进位置屏障：获批后屏障解除，会把缓存复用变成少位移；
/// 停止线本身即预览的硬界，与生成预检 `placement_motion` 的
/// admission_barrier 同形态）。`overlay.exclude_stop_hop` 传入本次待
/// 申请门时按合同 §3.1.1 排除该门自身的停止目标。
pub(in crate::kernel) fn application_stop_barrier(
    read: crate::kernel::phase::StepReadView<'_>,
    state: &VehicleState,
    delta_s: f32,
    compiled: &crate::kernel::tables::CompiledRoute,
    profile: laneflow_static_network::VehicleProfileView,
    conflict_read: crate::kernel::conflict::ConflictRead<'_>,
    overlay: crate::kernel::tick::ResourceStopOverlay,
) -> Result<Option<crate::kernel::tick::ResourceBarrier>, StepError> {
    Ok(read
        .resource_stop_at(
            state,
            delta_s,
            compiled,
            Some(profile),
            None,
            crate::kernel::tick::ResourceStopSurface {
                overlay,
                conflict_read,
                staged: StagedPassages::default(),
            },
        )?
        .and_then(|barrier| barrier.stop)
        .map(|stop| crate::kernel::tick::ResourceBarrier {
            constraint: stop,
            stop: Some(stop),
        }))
}

pub(in crate::kernel) fn gate_may_be_reached_on_route(
    read: crate::kernel::phase::StepReadView<'_>,
    route: &crate::kernel::tables::CompiledRoute,
    state: crate::kernel::vehicle_store::MotionPosition,
    speed_mm_s: u32,
    profile: VehicleProfileOrdinal,
    delta_s: f32,
) -> bool {
    #[cfg(test)]
    if CONFLICT_FULL_SCAN.with(std::cell::Cell::get) {
        return true;
    }
    let cursor = if state.progress_mm == 0 && state.carry_um == 0 {
        state.route_edge_index.saturating_sub(1)
    } else {
        state.route_edge_index
    };
    let Some(hop) = route
        .gate_hops
        .get(route.gate_hops.partition_point({
            #[cfg(test)]
            crate::kernel::route_query_research::note_search("conflict_tick:45");
            |hop| *hop < cursor
        }))
        .copied()
    else {
        return false;
    };
    if hop < state.route_edge_index {
        return true;
    }
    let Some(profile) = read
        .binding
        .revision
        .traffic()
        .relations()
        .vehicle_profile(profile)
    else {
        return true;
    };
    let Some(reach) =
        crate::kernel::tick::MotionReach::from_tick(speed_mm_s, profile.max_accel(), delta_s)
    else {
        return true;
    };
    match crate::kernel::tables::distance_to_occurrence_start(
        &route.occurrence_segments,
        &route.occurrence_offsets,
        &route.segment_totals,
        state.route_edge_index as usize,
        state.progress_mm,
        hop as usize + 1,
    ) {
        Some(BoundedDistance::Finite(distance)) => !reach.excludes(distance),
        Some(BoundedDistance::BeyondFinite) | None => true,
    }
}

/// 只有完整 Active 位、完整句柄及逻辑位置同时匹配，才消费同拍 P2 结果。
pub(super) fn cached_gate_may_be_reached(
    read: crate::kernel::phase::StepReadView<'_>,
    cache: &[crate::kernel::tick::MotionCacheEntry],
    state: &VehicleState,
    update_sequence: usize,
    cache_index: usize,
    delta_s: f32,
) -> bool {
    cached_gate_reachability(cache, state.handle, update_sequence, cache_index)
        .unwrap_or_else(|| gate_may_be_reached(read, state, delta_s))
}

/// 同拍 P2 已算出的门可达性；缓存位不匹配或未算时返回 `None`，由调用方现算。
/// 不读整车状态，可在组装状态之前排除车辆。
pub(super) fn cached_gate_reachability(
    cache: &[crate::kernel::tick::MotionCacheEntry],
    vehicle: VehicleHandle,
    update_sequence: usize,
    cache_index: usize,
) -> Option<bool> {
    #[cfg(test)]
    if CONFLICT_FULL_SCAN.with(std::cell::Cell::get) {
        return Some(true);
    }
    cache
        .get(cache_index)
        .filter(|entry| entry.vehicle == vehicle && entry.update_sequence == update_sequence)
        .and_then(|entry| entry.gate_reachable)
}

/// Conflict 决定的稳定动态路线锚点。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConflictRouteAnchor {
    pub(crate) route: RouteHandle,
    pub(crate) maneuver_occurrence_index: u32,
    pub(crate) hop: u32,
}

impl ConflictRouteAnchor {
    /// 锚点所属的动态路线句柄。
    #[must_use]
    pub const fn route(self) -> RouteHandle {
        self.route
    }
    /// 路线内的机动路径出现记录下标。
    #[must_use]
    pub const fn maneuver_occurrence_index(self) -> u32 {
        self.maneuver_occurrence_index
    }
    /// 决定发生的路线 hop（准入 Gate 所在边下标）。
    #[must_use]
    pub const fn hop(self) -> u32 {
        self.hop
    }
}

/// successful tick 内一个候选没有取得完整组合资源的稳定归因。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConflictNoGrantReason {
    /// Waiting 准入因容量拒绝，连带组合资源拒绝。
    WaitingCapacity,
    /// Waiting 准入因物理存储拒绝，连带组合资源拒绝。
    WaitingPhysicalStorage,
    /// 组合资源依赖在 Waiting 依赖图中成环。
    WaitingCycle,
    /// 冲突 zone/cell 已被其它 owner 占用或提交。
    ConflictOccupied,
    /// 另一来向已有更优先的有效资格，且本车在该 Gate 前仍可紧急停车。
    PlatoonTruncated,
    /// 后随间隙不足：滞后基准（实际清空或切换保守起点 `CutoverFloor`）起算
    /// 的已逝时间小于 required lag。
    LagGap,
    /// 接近估计不可证明，保守拒绝 crossing。
    ApproachUnprovable,
    /// 前导间隙不足：对方保守最早到达早于或等于 required lead（仅严格更晚
    /// 被接受）。
    LeadGap,
    /// 无法派生下游 claim：清空目标越过路线存储上界、前方车辆间隙不足，或
    /// 目标位于下一 Gate/等待停车/预留停车之后。
    DownstreamStorageBoundary,
    /// 下游 claim 区间与既有 claim（含 follower 最小间隙）冲突。
    DownstreamClaimConflict,
}

/// 刚完成 successful tick 的 Conflict 决定。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConflictDecisionOutcome {
    /// 门规则拒绝，未进入组合资源求值。
    NotEvaluated,
    /// 该 Gate 无 passage 资源要求，无需求值；仅当 finalized 运动确实过门时
    /// 发布该结果。
    NotRequired,
    /// 组合资源全部取得；为阶段性授予——运动投影回落到门上时不提交授予。
    Granted,
    /// 未取得组合资源，附稳定归因。
    NoGrant(ConflictNoGrantReason),
}

/// 一条 Conflict/Gate 组合资源决定。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConflictDecision {
    pub(crate) vehicle: VehicleHandle,
    pub(crate) vehicle_update_sequence: u32,
    pub(crate) anchor: ConflictRouteAnchor,
    pub(crate) passage: Option<ConflictPassageOccurrenceLocator>,
    pub(crate) outcome: ConflictDecisionOutcome,
}

impl ConflictDecision {
    /// 决定针对的车辆句柄。
    #[must_use]
    pub const fn vehicle(self) -> VehicleHandle {
        self.vehicle
    }
    /// 车辆在稳定更新顺序中的下标。
    #[must_use]
    pub const fn vehicle_update_sequence(self) -> u32 {
        self.vehicle_update_sequence
    }
    /// 决定的稳定动态路线锚点。
    #[must_use]
    pub const fn anchor(self) -> ConflictRouteAnchor {
        self.anchor
    }
    /// 涉及的冲突通行段出现记录 locator；无 passage 资源时为 `None`。
    #[must_use]
    pub const fn passage(self) -> Option<ConflictPassageOccurrenceLocator> {
        self.passage
    }
    /// 本拍决定结果（授予、未要求或拒绝归因）。
    #[must_use]
    pub const fn outcome(self) -> ConflictDecisionOutcome {
        self.outcome
    }
}

/// 等待组合仲裁的单车 Conflict 候选及其工作区切片。
#[derive(Clone, Copy, Debug)]
pub(crate) struct ConflictCandidate {
    pub(crate) vehicle: VehicleHandle,
    pub(crate) vehicle_update_sequence: u32,
    pub(crate) key: ConflictCandidateOrderKey,
    pub(crate) anchor: ConflictRouteAnchor,
    pub(crate) passage: Option<ConflictPassageOccurrenceLocator>,
    pub(crate) passage_range: Option<ConflictPassageRange>,
    pub(crate) cells_start: usize,
    pub(crate) cells_end: usize,
    pub(crate) downstream_start: usize,
    pub(crate) downstream_end: usize,
    pub(crate) downstream_target: Option<DownstreamRoutePoint>,
    pub(crate) follower_min_gap_mm: u32,
    pub(crate) waiting_zone: Option<WaitingZoneOrdinal>,
    pub(crate) preflight_no_grant: Option<ConflictNoGrantReason>,
}

/// 候选规范排序的紧凑键：（完整候选键, 更新序号）编码成两个 `u128`，末位是原下标。
pub(crate) type CandidateOrderKey = (u128, u128, u32);

/// 候选按（完整候选键, 更新序号）规范排序。候选体较大、键比较字段多，先把键
/// 编码成两个 `u128` 排序，再沿置换环原地交换，每个候选只搬一次；键相同时保持
/// 原有先后。键缓冲容量与候选相同，预留失败时直接整体排序，结果相同。
pub(super) fn sort_conflict_candidates(
    candidates: &mut [ConflictCandidate],
    order: &mut Vec<CandidateOrderKey>,
) {
    #[cfg(test)]
    super::permutation_tests::permute(candidates, true);
    order.clear();
    if u32::try_from(candidates.len()).is_err() || order.try_reserve(candidates.len()).is_err() {
        candidates
            .sort_unstable_by_key(|candidate| (candidate.key, candidate.vehicle_update_sequence));
        return;
    }
    order.extend(candidates.iter().zip(0_u32..).map(|(candidate, index)| {
        let (high, low) = candidate.key.packed(candidate.vehicle_update_sequence);
        (high, low, index)
    }));
    order.sort_unstable();
    permute_by_order(candidates, order);
}

/// 按已排序的 `order` 原地置换：`order[i].2` 是应落到 i 的原下标；处理过的
/// 位置把下标改成自身作标记。
pub(super) fn permute_by_order<T>(values: &mut [T], order: &mut [CandidateOrderKey]) {
    for start in 0..order.len() {
        if order[start].2 as usize == start {
            continue;
        }
        let mut at = start;
        loop {
            let from = order[at].2 as usize;
            order[at].2 = at as u32;
            if from == start {
                break;
            }
            values.swap(at, from);
            at = from;
        }
    }
}

/// 暂存决定的规范键：（更新序号, hop, 通行地址）。
pub(super) fn staged_decision_key(
    decision: &ConflictDecision,
) -> (u32, u32, Option<crate::ConflictPassageAddress>) {
    (
        decision.vehicle_update_sequence,
        decision.anchor.hop,
        decision.passage.map(|passage| passage.address()),
    )
}

/// 暂存决定按规范键排序：键无损编码成两个 `u128`（整数比较与元组比较一致），
/// 连同原下标排序后原地置换；键缓冲预留失败时直接按键排序。
pub(super) fn sort_staged_decisions(
    decisions: &mut [ConflictDecision],
    order: &mut Vec<CandidateOrderKey>,
) {
    #[cfg(test)]
    super::permutation_tests::permute(decisions, false);
    order.clear();
    if u32::try_from(decisions.len()).is_err() || order.try_reserve(decisions.len()).is_err() {
        decisions.sort_unstable_by_key(staged_decision_key);
        return;
    }
    order.extend(decisions.iter().zip(0_u32..).map(|(decision, index)| {
        let (sequence, hop, address) = staged_decision_key(decision);
        let (present, zone, stream, local) = address.map_or((0, 0, 0, 0), |address| {
            (
                1_u128,
                address.zone().raw(),
                address.stream().raw(),
                address.passage_local_index(),
            )
        });
        let high = (u128::from(sequence) << 96)
            | (u128::from(hop) << 64)
            | (present << 32)
            | u128::from(zone);
        let low = (u128::from(stream) << 32) | u128::from(local);
        (high, low, index)
    }));
    order.sort_unstable();
    permute_by_order(decisions, order);
}

/// 单 hop Gate 决定求值的共用输出（融合/分发同一实现）。
pub(super) struct GateHopEvaluation {
    pub(super) anchor: ConflictRouteAnchor,
    pub(super) passage: Option<crate::ConflictPassageOccurrenceLocator>,
    pub(super) range: crate::kernel::tables::ConflictGateRange,
    pub(super) outcome: Option<crate::ConflictDecisionOutcome>,
    /// DenyAndStop 为 None（其 outcome=Some，调用方早退）；到达资源候选
    /// 路径时必为 Some。
    pub(super) kind: Option<GateCandidateKind>,
    pub(super) waiting_zone: Option<laneflow_static_contract::WaitingZoneOrdinal>,
}

/// 共用领域段（#706 R3-3a）：单 hop Gate 决定求值——maneuver 定位、
/// anchor/range/passage 构造、policy 决定与 outcome 仲裁（waiting plan
/// 组合）。Ok(outcome=Some) → 无资源决定；Ok(outcome=None) → 资源候选
/// #1272：从拍初位置到该门所在 hop 边末（停止线）的有限距离。
pub(crate) fn gate_hop_line_distance(
    compiled: &crate::kernel::tables::CompiledRoute,
    state: &crate::kernel::vehicle_store::MotionPosition,
    gate_hop: u32,
) -> Option<u32> {
    let to = usize::try_from(gate_hop).ok()?.checked_add(1)?;
    match crate::kernel::tables::distance_to_occurrence_start(
        &compiled.occurrence_segments,
        &compiled.occurrence_offsets,
        &compiled.segment_totals,
        state.route_edge_index as usize,
        state.progress_mm,
        to,
    )? {
        laneflow_static_network::BoundedDistance::Finite(mm) => Some(mm),
        laneflow_static_network::BoundedDistance::BeyondFinite => None,
    }
}

/// #1272：困境区豁免后的候选保护等级——取该门规则绿列的解释结果，
/// 保留原判级（保护型 Protected、许可型 Permissive）。
pub(super) fn gate_green_column_decision(
    read: crate::kernel::phase::StepReadView<'_>,
    gate: laneflow_static_contract::ManeuverGateOrdinal,
    profile: VehicleProfileOrdinal,
) -> Option<GatePolicyDecision> {
    let gate_view = read
        .binding
        .revision
        .traffic()
        .relations()
        .maneuver_gate(gate)?;
    let class = read
        .binding
        .revision
        .traffic()
        .relations()
        .vehicle_profile(profile)
        .map(|p| p.class())?;
    let rule = read.policy().and_then(|policy| policy.gate(gate, class))?;
    let signal_group = gate_view.signal_group();
    // 困境区发生在黄灯相位：按相位保护表沿用向前最近绿灯的等级。
    let interpretation =
        read.gate_interpretation_at_time(*rule, signal_group, read.committed.time_ms)?;
    crate::kernel::conflict::interpret_gate_policy(
        *rule,
        interpretation,
        signal_group.is_some(),
        Some(laneflow_static_contract::SignalAspect::Green),
    )
}

/// （kind/waiting_zone 有效）。融合与分发同一实现。
pub(super) fn evaluate_gate_hop(
    read: crate::kernel::phase::StepReadView<'_>,
    state: VehicleState,
    compiled: &crate::kernel::tables::CompiledRoute,
    gate_hop: u32,
    waiting: Option<crate::kernel::tables::WaitingOccurrence>,
    waiting_plan: Option<crate::kernel::waiting::WaitingVehiclePlan>,
) -> Result<GateHopEvaluation, StepError> {
    let maneuver_index = compiled.maneuvers.partition_point({
        #[cfg(test)]
        crate::kernel::route_query_research::note_search("conflict_tick:249");
        |entry| entry.exit_route_edge_index <= gate_hop
    });
    let range = compiled.conflict_gate_ranges[gate_hop as usize];
    if compiled
        .maneuvers
        .get(maneuver_index)
        .filter(|entry| entry.entry_route_edge_index <= gate_hop)
        .is_none()
    {
        return Err(StepError::ConflictInvariantViolation);
    }
    let anchor = ConflictRouteAnchor {
        route: state.route,
        maneuver_occurrence_index: u32::try_from(maneuver_index)
            .map_err(|_| StepError::ConflictInvariantViolation)?,
        hop: gate_hop,
    };
    let passage = if range.len != 0 {
        Some(
            read.conflict_passage_occurrence_locator(state.route, range.start)
                .ok_or(StepError::ConflictInvariantViolation)?,
        )
    } else {
        None
    };
    let gate = compiled.hop_gate[gate_hop as usize].ok_or(StepError::ConflictInvariantViolation)?;
    let decision = {
        let decision = read.gate_policy_decision(gate, state.profile);
        // #1272 黄灯困境区逐拍许可：拍初按紧急减速度停不住的黄灯门当拍
        // 放行为候选，候选保护等级保留该解释的原判级（绿列），让行义务
        // 与资源仲裁继续独立生效。
        if decision == GatePolicyDecision::DenyAndStop {
            let position = crate::kernel::vehicle_store::MotionPosition::from(&state);
            let distance_to_line = gate_hop_line_distance(compiled, &position, gate_hop);
            if distance_to_line.is_some_and(|mm| {
                read.gate_yellow_dilemma_exempt(gate, state.profile, state.speed_mm_s, mm)
            }) {
                gate_green_column_decision(read, gate, state.profile)
                    .unwrap_or(GatePolicyDecision::Candidate(GateCandidateKind::Permissive))
            } else {
                decision
            }
        } else {
            decision
        }
    };
    let outcome = match decision {
        GatePolicyDecision::DenyAndStop => Some(ConflictDecisionOutcome::NotEvaluated),
        GatePolicyDecision::Candidate(_) => {
            match waiting.and_then(|_| waiting_plan.filter(|plan| plan.entry_hop == gate_hop)) {
                Some(plan) => match plan.decision {
                    crate::WaitingDecisionOutcome::Granted => None,
                    crate::WaitingDecisionOutcome::NoGrant(
                        crate::WaitingNoGrantReason::Capacity,
                    ) => Some(ConflictDecisionOutcome::NoGrant(
                        ConflictNoGrantReason::WaitingCapacity,
                    )),
                    crate::WaitingDecisionOutcome::NoGrant(
                        crate::WaitingNoGrantReason::PhysicalStorage,
                    ) => Some(ConflictDecisionOutcome::NoGrant(
                        ConflictNoGrantReason::WaitingPhysicalStorage,
                    )),
                    _ => return Err(StepError::WaitingInvariantViolation),
                },
                None if waiting.is_some() => Some(ConflictDecisionOutcome::NoGrant(
                    ConflictNoGrantReason::WaitingPhysicalStorage,
                )),
                None if range.len == 0 => Some(ConflictDecisionOutcome::NotRequired),
                None => None,
            }
        }
    };
    Ok(GateHopEvaluation {
        anchor,
        passage,
        range,
        outcome,
        kind: match decision {
            GatePolicyDecision::Candidate(kind) => Some(kind),
            GatePolicyDecision::DenyAndStop => None,
        },
        waiting_zone: waiting.map(|entry| entry.zone),
    })
}

/// 已通过 Gate 法规与本地准入检查的资源请求入口。
pub(super) struct EvaluatedGate {
    pub(super) anchor: ConflictRouteAnchor,
    pub(super) passage: Option<ConflictPassageOccurrenceLocator>,
    pub(super) range: crate::kernel::tables::ConflictGateRange,
    pub(super) kind: GateCandidateKind,
    pub(super) waiting_zone: Option<WaitingZoneOrdinal>,
}

/// 资源获取期间已提交 owner 不变：候选多时先分段并行判定已提交占用，
/// 获取循环只对未被已提交 owner 挡住的候选查本拍暂存 owner，判定与逐个
/// 完整检查相同。
pub(super) fn committed_occupied_marks<'r>(
    read: crate::kernel::conflict::ConflictRead<'_>,
    candidates: &[ConflictCandidate],
    cells: &[crate::ConflictPassageAddress],
    execution: Option<&'r crate::kernel::execution::ExecutionResources>,
) -> Option<std::sync::MutexGuard<'r, Vec<u32>>> {
    let count = candidates.len();
    let resources = execution
        .filter(|resources| resources.coordinator_parallel() && count >= ACQUIRE_PRECHECK_ROWS)?;
    let mut marks = resources.sparse_indices()?;
    marks.clear();
    marks.try_reserve(count).ok()?;
    marks.resize(count, 0);
    let span = count
        .div_ceil(
            resources
                .dispatch_threads()
                .saturating_mul(4)
                .min(ACQUIRE_PRECHECK_MAX_PARTS),
        )
        .max(1);
    resources.for_each_part(&mut marks, span, |part, output| {
        for (offset, mark) in output.iter_mut().enumerate() {
            let candidate = &candidates[part * span + offset];
            *mark = u32::from(read.cells_committed_unavailable(
                candidate.vehicle,
                &cells[candidate.cells_start..candidate.cells_end],
            ));
        }
    });
    Some(marks)
}
