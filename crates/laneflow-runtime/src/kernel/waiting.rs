#[cfg(test)]
use crate::{TrafficTransitionEvent, TrafficTransitionKind, VehicleHandle};
#[cfg(test)]
use laneflow_static_contract::WaitingZoneOrdinal;

use crate::RouteHandle;
use crate::kernel::tables::{CompiledRoute, distance_to_occurrence_start};
use laneflow_static_network::BoundedDistance;

/// Waiting 遍历只消费位置、车型和成员关系，不读取速度/车长或其它运动列。
#[derive(Clone, Copy)]
pub(crate) struct WaitingTraversalInput {
    pub(crate) route: RouteHandle,
    pub(crate) profile: laneflow_static_contract::VehicleProfileOrdinal,
    pub(crate) position: super::vehicle_store::MotionPosition,
    pub(crate) status: crate::VehicleStatus,
    pub(crate) waiting_membership: Option<WaitingMembership>,
}

impl From<&crate::VehicleState> for WaitingTraversalInput {
    fn from(state: &crate::VehicleState) -> Self {
        Self {
            route: state.route,
            profile: state.profile,
            position: state.into(),
            status: state.status,
            waiting_membership: state.waiting_membership,
        }
    }
}

/// 本拍正式 motion 中已发现的非入口 Gate；只引用 updates 和编译路线。
#[derive(Clone, Copy, Debug)]
pub(crate) struct NonEntryGateAnchor {
    update_index: usize,
    maneuver_occurrence_index: u32,
    hop: u32,
}

/// 少于此行数时串行生成非入口决定；测试构建取 1，让多线程 fixture 走并行路径。
#[cfg(not(test))]
const NON_ENTRY_PARALLEL_ROWS: usize = 1_024;
#[cfg(test)]
const NON_ENTRY_PARALLEL_ROWS: usize = 1;
/// 并行生成的段数上限。
const NON_ENTRY_MAX_PARTS: usize = 128;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum NonEntryStatus {
    #[default]
    Complete,
    CacheMiss,
    AllocFailed,
}

/// 一段行的非入口决定；缓冲随池保留，段内顺序即行序。
#[derive(Default)]
pub(crate) struct NonEntryPart {
    decisions: Vec<WaitingDecision>,
    status: NonEntryStatus,
}

#[cfg(feature = "execution-evidence")]
impl NonEntryPart {
    pub(crate) fn retained_bytes(&self) -> u64 {
        crate::kernel::state::vec_bytes(&self.decisions)
    }
}

/// #1272 非入口 Waiting 决定发布的拍初有效门决定（F5 复审修）：黄灯困境区
/// 豁免的门按实际许可发布 `NotRequired`，与 Conflict 发布
/// （`conflict_tick::free_gate_decisions`）同一来源；灯色仍取本 tick 起始，
/// 发布后的信号刷新不改写历史决定。
pub(crate) fn non_entry_gate_outcome(
    read: crate::kernel::phase::StepReadView<'_>,
    gate: laneflow_static_contract::ManeuverGateOrdinal,
    profile: laneflow_static_contract::VehicleProfileOrdinal,
    speed_mm_s: u32,
    distance_to_line: Option<u32>,
) -> WaitingDecisionOutcome {
    if read.gate_is_restrictive(gate, profile)
        && distance_to_line
            .is_none_or(|mm| !read.gate_yellow_dilemma_exempt(gate, profile, speed_mm_s, mm))
    {
        WaitingDecisionOutcome::NotEvaluated
    } else {
        WaitingDecisionOutcome::NotRequired
    }
}

mod authority;
mod commit;
mod injection;
mod model;
mod plan_buffer;
pub(crate) use plan_buffer::WaitingPlans;
mod preview;
mod step;

#[cfg(test)]
pub(crate) use self::injection::*;
pub use self::model::{
    ManeuverTraversalPhase, ManeuverTraversalState, WaitingDecision, WaitingDecisionOutcome,
    WaitingMembership, WaitingMembershipReleaseRecord, WaitingNoGrantReason,
    WaitingProjectionReason, WaitingRouteAnchor, WaitingZoneMember, WaitingZoneSnapshot,
};
pub(crate) use self::model::{
    WaitingAdmissionClaim, WaitingBindingError, WaitingQueueEnds, WaitingQueueLink,
    WaitingStopConstraint, WaitingVehiclePlan, WaitingZoneState,
};

const fn waiting_membership_cursor_valid(
    route_edge_index: u32,
    occurrence: &crate::kernel::tables::WaitingOccurrence,
) -> bool {
    route_edge_index > occurrence.entry_hop && route_edge_index <= occurrence.release_hop
}

fn waiting_front_distance_mm(front: (u8, u64), follower: (u8, u64)) -> Option<u64> {
    match (front.0, follower.0) {
        (0, 0) | (1, 1) => follower.1.checked_sub(front.1),
        (0, 1) => u64::MAX.checked_sub(front.1)?.checked_add(follower.1),
        _ => None,
    }
}

fn post_step_physical_rank(
    compiled: &CompiledRoute,
    state: &crate::VehicleState,
    release_hop: u32,
) -> Option<(u8, u64)> {
    let release_index = usize::try_from(release_hop).ok()?.checked_add(1)?;
    let cursor = usize::try_from(state.route_edge_index).ok()?;
    if cursor >= release_index {
        let distance = distance_to_occurrence_start(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            release_index,
            0,
            cursor,
        )?;
        let BoundedDistance::Finite(to_edge_start) = distance else {
            return None;
        };
        let beyond = u64::from(to_edge_start).checked_add(u64::from(state.progress_mm))?;
        Some((0, u64::MAX - beyond))
    } else {
        let distance = distance_to_occurrence_start(
            &compiled.occurrence_segments,
            &compiled.occurrence_offsets,
            &compiled.segment_totals,
            cursor,
            state.progress_mm,
            release_index,
        )?;
        let BoundedDistance::Finite(remaining) = distance else {
            return None;
        };
        Some((1, u64::from(remaining)))
    }
}

fn non_entry_gate_anchors<'a>(
    compiled: &'a CompiledRoute,
    old_cursor: u32,
    next: impl Into<super::vehicle_store::MotionPosition>,
    lengths: &'a [u32],
) -> impl Iterator<Item = (u32, u32)> + 'a {
    let next = next.into();
    #[cfg(test)]
    NON_ENTRY_DISCOVERY_VISITS.set(NON_ENTRY_DISCOVERY_VISITS.get() + 1);
    let same_edge_interior = old_cursor == next.route_edge_index
        && compiled
            .edges
            .get(old_cursor as usize)
            .and_then(|edge| lengths.get(edge.index()))
            .is_some_and(|length| next.progress_mm < *length);
    let start = if same_edge_interior {
        compiled.gate_hops.len()
    } else {
        compiled.gate_hops.partition_point({
            #[cfg(test)]
            super::route_query_research::note_search("waiting:2900");
            |hop| *hop < old_cursor
        })
    };
    compiled.gate_hops[start..]
        .iter()
        .copied()
        .take_while(move |hop| *hop <= next.route_edge_index)
        .filter_map(move |hop| non_entry_gate_anchor(compiled, next, hop as usize, lengths))
}

fn non_entry_gate_anchor(
    compiled: &CompiledRoute,
    preview: impl Into<super::vehicle_store::MotionPosition>,
    hop: usize,
    lengths: &[u32],
) -> Option<(u32, u32)> {
    let preview = preview.into();
    let hop_u32 = u32::try_from(hop).ok()?;
    compiled.hop_gate.get(hop).copied().flatten()?;
    if compiled
        .waiting
        .binary_search_by_key(
            {
                #[cfg(test)]
                super::route_query_research::note_search("waiting:2918");
                &hop_u32
            },
            |occurrence| occurrence.entry_hop,
        )
        .is_ok()
    {
        return None;
    }
    if preview.route_edge_index <= hop_u32
        && !front_at_hop_boundary(compiled, preview, hop_u32, lengths)
    {
        return None;
    }
    maneuver_index_at_hop(compiled, hop_u32)
        .and_then(|index| u32::try_from(index).ok())
        .map(|maneuver_index| (maneuver_index, hop_u32))
}

fn next_crossed_waiting(
    compiled: &CompiledRoute,
    occurrence_index: u32,
    preview_route_edge_index: u32,
) -> Option<&crate::kernel::tables::WaitingOccurrence> {
    // Waiting 按路线 entry hop 排序；未越过紧邻入口就不可能越过后缀入口。
    compiled
        .waiting
        .get(occurrence_index as usize + 1)
        .filter(|occurrence| {
            #[cfg(test)]
            count_waiting_lookup(3);
            preview_route_edge_index > occurrence.entry_hop
        })
}

fn maneuver_index_at_hop(compiled: &CompiledRoute, hop: u32) -> Option<usize> {
    let index = compiled.maneuvers.partition_point({
        #[cfg(test)]
        super::route_query_research::note_search("waiting:2950");
        |maneuver| {
            #[cfg(test)]
            count_waiting_lookup(1);
            maneuver.exit_route_edge_index <= hop
        }
    });
    compiled
        .maneuvers
        .get(index)
        .and_then(|maneuver| (maneuver.entry_route_edge_index <= hop).then_some(index))
}

fn reserve_waiting_exact<T>(
    values: &mut Vec<T>,
    additional: usize,
) -> Result<(), crate::StepError> {
    let missing = additional.saturating_sub(values.capacity().saturating_sub(values.len()));
    if missing == 0 {
        return Ok(());
    }
    #[cfg(test)]
    if waiting_reservation_injected_failure() {
        return Err(crate::StepError::WaitingScratchAllocFailed);
    }
    values
        .try_reserve_exact(additional)
        .map_err(|_| crate::StepError::WaitingScratchAllocFailed)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum WaitingPlanError {
    Waiting,
    Conflict,
}

impl From<WaitingPlanError> for crate::StepError {
    fn from(error: WaitingPlanError) -> Self {
        match error {
            WaitingPlanError::Waiting => Self::WaitingInvariantViolation,
            WaitingPlanError::Conflict => Self::ConflictInvariantViolation,
        }
    }
}

impl From<crate::kernel::conflict_tick::ConflictInvariant> for WaitingPlanError {
    fn from(_: crate::kernel::conflict_tick::ConflictInvariant) -> Self {
        Self::Conflict
    }
}

/// 一个预览对应的本车 Waiting 计划：只读已提交状态、路线与门策略。
/// 不产生计划返回 `Ok(None)`，错误与计划内容与逐车串行求值相同。
fn waiting_plan_for_preview(
    view: crate::kernel::phase::StepReadView<'_>,
    update_sequence: usize,
    preview: super::vehicle_store::MotionValue,
    delta_s: f32,
) -> Result<Option<WaitingVehiclePlan>, WaitingPlanError> {
    let vehicle = view.committed.live_order[update_sequence];
    let state = view
        .vehicle_state(vehicle)
        .ok_or(WaitingPlanError::Waiting)?;
    let preview = preview.apply(state);
    let compiled = view
        .compiled_route(state.route)
        .ok_or(WaitingPlanError::Waiting)?;
    // Waiting 区间按路线顺序且不重叠；既有 membership 的 entry 已在 cursor 后方。
    let first_pending = compiled.waiting.partition_point({
        #[cfg(test)]
        super::route_query_research::note_search("waiting:1962");
        |occurrence| occurrence.entry_hop < state.route_edge_index
    });
    let Some((occurrence_index, occurrence)) = compiled
        .waiting
        .iter()
        .copied()
        .enumerate()
        .skip(first_pending)
        .find(|(_, occurrence)| {
            let held = state.waiting_membership.is_some_and(|membership| {
                membership.waiting_zone == occurrence.zone
                    && membership.release_hop == occurrence.release_hop
            }) && state.maneuver_traversal.is_some_and(|traversal| {
                traversal.maneuver_occurrence_index == occurrence.maneuver_index
            });
            !held && state.route_edge_index <= occurrence.entry_hop
        })
    else {
        return Ok(None);
    };
    let entry_index = usize::try_from(occurrence.entry_hop)
        .ok()
        .and_then(|value| value.checked_add(1))
        .ok_or(WaitingPlanError::Waiting)?;
    let approach_distance_mm = match distance_to_occurrence_start(
        &compiled.occurrence_segments,
        &compiled.occurrence_offsets,
        &compiled.segment_totals,
        state.route_edge_index as usize,
        state.progress_mm,
        entry_index,
    ) {
        Some(BoundedDistance::Finite(value)) => value,
        Some(BoundedDistance::BeyondFinite) | None => return Ok(None),
    };
    let entry_gate = compiled
        .hop_gate
        .get(occurrence.entry_hop as usize)
        .copied()
        .flatten()
        .ok_or(WaitingPlanError::Waiting)?;
    let mut preview_crossed = preview.route_edge_index > occurrence.entry_hop;
    if !preview_crossed {
        // R6-1 复审修：申请预览按合同 §3.1.1 排除本次待申请 Waiting 自身
        // 的停止目标（获批即解除；其他资源的停止义务仍有效）。基础预览
        // 纳入拍初停止后未过入口的，用排除版复核「若获批本拍可进入」——
        // 满载区仍产生可观察的 Capacity/PhysicalStorage 拒绝，而不是落到
        // 派发处的兜底拒绝理由。
        // R7 复审收紧：只有本门的停止目标确实作为**最近**拍初停止参与
        // 归约时，排除它才可能改变结果（更近的停止绑定更紧、更远/空门
        // 没有可排除的目标）——与 Conflict 派发 `tick_stop_hop == gate_hop`
        // 同一判据与证据来源，空区/窗外远区不再重复完整运动计算。
        let profile = view
            .binding
            .profiles
            .get(state.profile)
            .ok_or(WaitingPlanError::Waiting)?;
        let tick_stop_hop = super::conflict_tick::application_stop_barrier(
            view,
            &state,
            delta_s,
            compiled,
            profile,
            view.conflict_read(),
            crate::kernel::tick::ResourceStopOverlay::default(),
        )?
        .map(|barrier| barrier.constraint.hop);
        if tick_stop_hop == Some(occurrence.entry_hop) {
            let barrier = super::conflict_tick::application_stop_barrier(
                view,
                &state,
                delta_s,
                compiled,
                profile,
                view.conflict_read(),
                crate::kernel::tick::ResourceStopOverlay {
                    exclude_stop_hop: Some(occurrence.entry_hop),
                    ..Default::default()
                },
            )?;
            // 复算沿用同一前视界（leader 查询范围与基础预览一致），不重
            // 复与自身排除无关的查询。
            let horizon =
                crate::kernel::tick::leader_query_horizon(state.speed_mm_s, profile, delta_s);
            if let Some(application) = view.preview_active_vehicle_with_basis_output(
                state, delta_s, None, barrier, horizon, None,
            ) {
                preview_crossed = application.next.route_edge_index > occurrence.entry_hop;
            }
        }
    }
    let preview_at_boundary = front_at_hop_boundary(
        compiled,
        &preview,
        occurrence.entry_hop,
        view.binding.revision.traffic().lane_lengths_millimetres(),
    );
    let decision = if preview_crossed {
        WaitingDecisionOutcome::Granted
    } else if preview_at_boundary && view.gate_is_restrictive(entry_gate, state.profile) {
        WaitingDecisionOutcome::NotEvaluated
    } else {
        return Ok(None);
    };
    Ok(Some(WaitingVehiclePlan {
        vehicle,
        vehicle_update_sequence: u32::try_from(update_sequence)
            .map_err(|_| WaitingPlanError::Waiting)?,
        occurrence_index: u32::try_from(occurrence_index).map_err(|_| WaitingPlanError::Waiting)?,
        zone: occurrence.zone,
        maneuver_index: occurrence.maneuver_index,
        entry_hop: occurrence.entry_hop,
        release_hop: occurrence.release_hop,
        approach_distance_mm,
        preview_route_edge_index: preview.route_edge_index,
        decision,
        stop_hop: None,
        stop_zone: None,
        stop_maneuver_index: None,
        projection: None,
        admission_sequence: None,
    }))
}

fn front_at_hop_boundary(
    compiled: &CompiledRoute,
    state: impl Into<super::vehicle_store::MotionPosition>,
    hop: u32,
    lengths: &[u32],
) -> bool {
    let state = state.into();
    if state.route_edge_index != hop {
        return false;
    }
    compiled
        .edges
        .get(hop as usize)
        .and_then(|edge| lengths.get(edge.index()))
        .is_some_and(|length| state.progress_mm == *length)
}

fn front_strictly_upstream(
    compiled: &CompiledRoute,
    state: &crate::VehicleState,
    hop: u32,
    lengths: &[u32],
) -> bool {
    if state.route_edge_index < hop {
        return true;
    }
    if state.route_edge_index > hop {
        return false;
    }
    compiled
        .edges
        .get(hop as usize)
        .and_then(|edge| lengths.get(edge.index()))
        .is_some_and(|length| state.progress_mm < *length)
}

fn first_gate_hop(
    compiled: &CompiledRoute,
    maneuver: &crate::kernel::tables::ManeuverOccurrence,
) -> Option<u32> {
    let start = compiled.gate_hops.partition_point({
        #[cfg(test)]
        super::route_query_research::note_search("waiting:3019");
        |hop| *hop < maneuver.entry_route_edge_index
    });
    compiled
        .gate_hops
        .get(start)
        .copied()
        .filter(|hop| *hop < maneuver.exit_route_edge_index)
}

#[cfg(test)]
#[path = "tests/waiting.rs"]
pub(crate) mod tests;
