//! 生成与替换车辆的运动安全准入。停车驶出复用其中的横移保护区间及制动距离检查。

use std::cell::Cell;
use std::cmp::Reverse;
use std::collections::BinaryHeap;

use super::conflict::intervals_conflict;
use super::conflict::{ApproachEstimate, ApproachFrontierCell, PreparedApproachEta};
use super::diverging::FirstRefused;
use super::entry_frontier::{
    CachedOccurrence, FrontierMaintenance, PreparedSignalApproach, finite_entry_distance,
    held_entry_mm, horizon_reach_mm,
};
use super::held_approach::{self, NEW_VEHICLE};
use super::occupancy::LeaderQueryHorizon;
use super::phase::{NewVehicle, StepReadView};
use super::state::{
    ApproachNote, ContenderBuilt, ContenderRank, DeferredGap, NO_LINK, OwnerContribution,
    RouteContenderLink, TouchedTable, WaitingEntrant, ZoneContender,
};
use super::tables::{
    body_interval_slots, distance_to_occurrence_start, for_each_admission_interval,
    for_each_occupancy_interval, occupancy_front_gap,
};
use super::tick::{NewcomerRequest, PlacementMotion, PlacementMotionError, leader_query_horizon};
use crate::kernel::units::ceil_mm;
use crate::{
    GateCandidateKind, GatePolicyDecision, SpawnError, VehicleHandle, VehicleSpawnInput,
    VehicleState, VehicleStatus,
};
use laneflow_static_contract::{
    ManeuverGateOrdinal, ParticipantStreamOrdinal, VehicleProfileOrdinal,
};
use laneflow_static_network::BoundedDistance;

struct ReachedGate {
    hop: u32,
    gate: Option<ManeuverGateOrdinal>,
    zones: Vec<usize>,
    streams: Vec<ParticipantStreamOrdinal>,
    has_waiting: bool,
    waiting_member: bool,
    crossed_waiting: bool,
}

struct ContenderNotes {
    cells: Vec<ApproachNote>,
    ranks: Vec<(usize, ContenderRank, u32)>,
    waiting: Option<(usize, u32, WaitingEntrant)>,
}

#[cfg(test)]
thread_local! {
    static FOLLOWER_CANDIDATES: Cell<u64> = const { Cell::new(0) };
    static EDGE_ROUTE_LIMIT: Cell<u64> = const { Cell::new(u32::MAX as u64) };
}
#[cfg(test)]
crate::kernel::execution::carry_hooks!(carry_test_hooks: FOLLOWER_CANDIDATES, EDGE_ROUTE_LIMIT);

/// 「边 → 路线」压缩稀疏行能容纳的路线经过边总次数：下标是 `u32`。
#[cfg(not(test))]
fn edge_route_limit() -> u64 {
    u64::from(u32::MAX)
}

#[cfg(test)]
fn edge_route_limit() -> u64 {
    EDGE_ROUTE_LIMIT.with(Cell::get)
}

#[cfg(test)]
pub(crate) fn set_edge_route_limit(limit: u64) {
    EDGE_ROUTE_LIMIT.with(|cell| cell.set(limit));
}

#[cfg(any(test, feature = "placement-fixtures"))]
thread_local! {
    static FAIL_CONTENDER_RESERVE: Cell<u16> = const { Cell::new(0) };
    static FAIL_NOTE_RESERVE: Cell<bool> = const { Cell::new(false) };
    static INCREMENTAL_VISITS: Cell<u64> = const { Cell::new(0) };
    static REBUILD_SCANS: Cell<u64> = const { Cell::new(0) };
    static RECHECK_BODY_CHECKS: Cell<u64> = const { Cell::new(0) };
    static REBUILD_PREVIEWS: Cell<u64> = const { Cell::new(0) };
    static LAZY_SOURCES: Cell<u64> = const { Cell::new(0) };
    static FULL_CONTENDER_REBUILD: Cell<bool> = const { Cell::new(false) };
    static EDGE_ROUTE_REBUILDS: Cell<u64> = const { Cell::new(0) };
    static ZONE_ROUTE_REBUILDS: Cell<u64> = const { Cell::new(0) };
    static DEFERRED_EVALUATIONS: Cell<u64> = const { Cell::new(0) };
    static TOUCHED_CLEARS: Cell<u64> = const { Cell::new(0) };
}
#[cfg(any(test, feature = "placement-fixtures"))]
crate::kernel::execution::carry_hooks!(carry_fixture_hooks: FAIL_CONTENDER_RESERVE, FAIL_NOTE_RESERVE, INCREMENTAL_VISITS, REBUILD_SCANS, RECHECK_BODY_CHECKS, REBUILD_PREVIEWS, LAZY_SOURCES, FULL_CONTENDER_REBUILD, EDGE_ROUTE_REBUILDS, ZONE_ROUTE_REBUILDS, DEFERRED_EVALUATIONS, TOUCHED_CLEARS);

#[cfg(any(test, feature = "placement-fixtures"))]
const FAIL_BEST: u16 = 1;
#[cfg(any(test, feature = "placement-fixtures"))]
const FAIL_CELL: u16 = 2;
#[cfg(any(test, feature = "placement-fixtures"))]
const FAIL_WAITING: u16 = 4;
#[cfg(any(test, feature = "placement-fixtures"))]
const FAIL_DOWNSTREAM: u16 = 8;
#[cfg(any(test, feature = "placement-fixtures"))]
const FAIL_ORDER: u16 = 16;
#[cfg(any(test, feature = "placement-fixtures"))]
const FAIL_REFRESH: u16 = 32;
#[cfg(any(test, feature = "placement-fixtures"))]
const FAIL_RECHECK_SCRATCH: u16 = 64;
#[cfg(any(test, feature = "placement-fixtures"))]
const FAIL_REACH_MASK: u16 = 128;
#[cfg(any(test, feature = "placement-fixtures"))]
const FAIL_DEFERRED: u16 = 256;
#[cfg(any(test, feature = "placement-fixtures"))]
const FAIL_TABLES: u16 = FAIL_BEST | FAIL_CELL | FAIL_WAITING;

/// 预检里哪一块名单内存要按失败处理。只给测试注入。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AdmissionReserve {
    /// 每个路口的申请者名单。
    Best,
    /// 冲突格点到达。
    Cell,
    /// 排队进入者名单。
    Waiting,
    /// 下游声明的临时区间。
    Downstream,
    /// 排序前留出的工作区。
    Order,
    /// 车已经放进世界之后，刷新旧名单用的临时表。
    Refresh,
    /// 复核车身时按车辆去重的可选位图。失败时退回逐条判定，不报错。
    RecheckScratch,
    /// 重建名单时标记这一拍可能够到门的车辆的可选位图。失败时退回逐辆预览，不报错。
    ReachMask,
    /// 按路线延后求值近门车的工作区。失败时这份名单照常立即求值，不报错。
    Deferred,
}

#[cfg(any(test, feature = "placement-fixtures"))]
fn reserve_bit(kind: AdmissionReserve) -> u16 {
    match kind {
        AdmissionReserve::Best => FAIL_BEST,
        AdmissionReserve::Cell => FAIL_CELL,
        AdmissionReserve::Waiting => FAIL_WAITING,
        AdmissionReserve::Downstream => FAIL_DOWNSTREAM,
        AdmissionReserve::Order => FAIL_ORDER,
        AdmissionReserve::Refresh => FAIL_REFRESH,
        AdmissionReserve::RecheckScratch => FAIL_RECHECK_SCRATCH,
        AdmissionReserve::ReachMask => FAIL_REACH_MASK,
        AdmissionReserve::Deferred => FAIL_DEFERRED,
    }
}

pub(crate) fn admission_reserve_denied(kind: AdmissionReserve) -> bool {
    #[cfg(any(test, feature = "placement-fixtures"))]
    {
        FAIL_CONTENDER_RESERVE.with(|cell| cell.get() & reserve_bit(kind) != 0)
    }
    #[cfg(not(any(test, feature = "placement-fixtures")))]
    {
        let _ = kind;
        false
    }
}

thread_local! {
    static NOTE_ALLOC_FAILED: Cell<bool> = const { Cell::new(false) };
}

/// 下一次「记下这一辆的到达和名次」时，小块预留按失败处理。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn set_contender_note_reserve_failure(fail: bool) {
    FAIL_NOTE_RESERVE.with(|cell| cell.set(fail));
}

/// 下一次争用名单的外层表预留按失败处理。只给测试注入分配失败。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn set_contender_reserve_failure(fail: bool) {
    FAIL_CONTENDER_RESERVE.with(|cell| cell.set(if fail { FAIL_TABLES } else { 0 }));
}

/// 只让指定的那一块预留失败。`false` 清掉全部注入。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn set_admission_reserve_failure(kind: AdmissionReserve, fail: bool) {
    FAIL_CONTENDER_RESERVE.with(|cell| {
        let bit = reserve_bit(kind);
        let next = if fail {
            cell.get() | bit
        } else {
            cell.get() & !bit
        };
        cell.set(next);
    });
}

#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn reset_contender_update_counts() {
    INCREMENTAL_VISITS.with(|cell| cell.set(0));
    REBUILD_SCANS.with(|cell| cell.set(0));
}

#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn incremental_contender_visits() -> u64 {
    INCREMENTAL_VISITS.with(Cell::get)
}

#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn contender_rebuild_scans() -> u64 {
    REBUILD_SCANS.with(Cell::get)
}

/// 复核目标收集中，按路线判定「是否碰到新车车身」的次数。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn recheck_body_checks() -> u64 {
    RECHECK_BODY_CHECKS.with(Cell::get)
}

/// 把上面的计数清零。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn reset_recheck_body_checks() {
    RECHECK_BODY_CHECKS.with(|cell| cell.set(0));
}

/// 「边 → 路线」压缩稀疏行的重建次数（含失败的尝试）。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn edge_route_rebuilds() -> u64 {
    EDGE_ROUTE_REBUILDS.with(Cell::get)
}

/// 把上面的计数清零。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn reset_edge_route_rebuilds() {
    EDGE_ROUTE_REBUILDS.with(|cell| cell.set(0));
}

/// 「冲突区 → 路线」压缩稀疏行的重建次数（含失败的尝试）。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn zone_route_rebuilds() -> u64 {
    ZONE_ROUTE_REBUILDS.with(Cell::get)
}

/// 按路线延后、读到时才求值的车数。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn deferred_evaluations() -> u64 {
    DEFERRED_EVALUATIONS.with(Cell::get)
}

/// 重建时只清写过表项的次数。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn touched_clears() -> u64 {
    TOUCHED_CLEARS.with(Cell::get)
}

/// 把上面三个计数清零。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn reset_deferred_counts() {
    ZONE_ROUTE_REBUILDS.with(|cell| cell.set(0));
    DEFERRED_EVALUATIONS.with(|cell| cell.set(0));
    TOUCHED_CLEARS.with(|cell| cell.set(0));
}

/// 最近一次名单重建里做过运动预览的车辆数。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn contender_rebuild_previews() -> u64 {
    REBUILD_PREVIEWS.with(Cell::get)
}

/// 本线程累计在读取格点时从 frontier 并入的来源车次数。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn contender_lazy_sources() -> u64 {
    LAZY_SOURCES.with(Cell::get)
}

/// 打开后名单重建不读 frontier，逐辆预览，作对拍参考。
#[cfg(any(test, feature = "placement-fixtures"))]
#[doc(hidden)]
pub fn set_full_contender_rebuild(enabled: bool) {
    FULL_CONTENDER_REBUILD.with(|cell| cell.set(enabled));
}

#[cfg(any(test, feature = "placement-fixtures"))]
fn full_contender_rebuild() -> bool {
    FULL_CONTENDER_REBUILD.with(Cell::get)
}

#[cfg(not(any(test, feature = "placement-fixtures")))]
const fn full_contender_rebuild() -> bool {
    false
}

fn contender_reserve<T>(
    items: &mut Vec<T>,
    additional: usize,
    kind: AdmissionReserve,
) -> Result<(), FreshAdmissionFailure> {
    if admission_reserve_denied(kind) {
        return Err(FreshAdmissionFailure::OccupancyAlloc);
    }
    items
        .try_reserve(additional)
        .map_err(|_| FreshAdmissionFailure::OccupancyAlloc)
}

fn note_reserve<T>(items: &mut Vec<T>, additional: usize) -> Option<()> {
    #[cfg(any(test, feature = "placement-fixtures"))]
    if FAIL_NOTE_RESERVE.with(Cell::get) {
        NOTE_ALLOC_FAILED.with(|cell| cell.set(true));
        return None;
    }
    match items.try_reserve(additional) {
        Ok(()) => Some(()),
        Err(_) => {
            NOTE_ALLOC_FAILED.with(|cell| cell.set(true));
            None
        }
    }
}

fn take_note_alloc() -> bool {
    NOTE_ALLOC_FAILED.with(|cell| cell.replace(false))
}

fn sort_waiting_entrants(entrants: &mut [WaitingEntrant]) -> Result<(), FreshAdmissionFailure> {
    let mut workspace = Vec::new();
    if admission_reserve_denied(AdmissionReserve::Order)
        || workspace.try_reserve(entrants.len()).is_err()
    {
        return Err(FreshAdmissionFailure::OccupancyAlloc);
    }
    workspace.extend_from_slice(entrants);
    mergesort_copy(entrants, &mut workspace, |left, right| {
        (left.approach_mm, left.update_sequence) < (right.approach_mm, right.update_sequence)
    });
    Ok(())
}

/// 用已经留好的两块等长缓冲区归并。比较次数随人数按对数增长，不再申请内存。
pub(super) fn mergesort_copy<T: Copy>(
    items: &mut [T],
    scratch: &mut [T],
    mut less: impl FnMut(&T, &T) -> bool,
) {
    fn pass<T: Copy>(
        source: &[T],
        dest: &mut [T],
        width: usize,
        less: &mut impl FnMut(&T, &T) -> bool,
    ) {
        let count = source.len();
        let mut start = 0usize;
        while start < count {
            let mid = start.saturating_add(width).min(count);
            let end = mid.saturating_add(width).min(count);
            let mut left = start;
            let mut right = mid;
            let mut slot = start;
            while slot < end {
                let take_left =
                    right >= end || (left < mid && !less(&source[right], &source[left]));
                dest[slot] = if take_left {
                    source[left]
                } else {
                    source[right]
                };
                if take_left {
                    left = left.saturating_add(1);
                } else {
                    right = right.saturating_add(1);
                }
                slot = slot.saturating_add(1);
            }
            start = end;
        }
    }

    let count = items.len();
    debug_assert_eq!(scratch.len(), count);
    let mut width = 1usize;
    let mut in_scratch = false;
    while width < count {
        if in_scratch {
            pass(scratch, items, width, &mut less);
        } else {
            pass(items, scratch, width, &mut less);
        }
        in_scratch = !in_scratch;
        width = width.saturating_mul(2);
    }
    if in_scratch {
        items.copy_from_slice(scratch);
    }
}

#[cfg(test)]
pub(crate) fn reset_follower_candidates() {
    FOLLOWER_CANDIDATES.set(0);
}

#[cfg(test)]
pub(crate) fn follower_candidates() -> u64 {
    FOLLOWER_CANDIDATES.with(Cell::get)
}

/// 新生成在重叠和裁决检查之后仍可能失败的原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FreshAdmissionFailure {
    /// 当前必须停车的门按紧急制动停不住。
    StopConstraint,
    /// 前方更低限速按紧急制动降不到。
    DownstreamSpeed,
    /// 已有移动后车会把候选当成直接前车，且无法安全制动。
    UnsafeFollower(VehicleHandle),
    /// 候选相对最近前车无法安全制动。
    UnsafeLeader(VehicleHandle),
    /// 候选的路线没有写明从哪里驶入当前分支。
    BranchOriginMissing,
    /// 派生占用索引重建时分配失败。
    OccupancyAlloc,
    /// 命令在占用索引重建点让出；活动世界丢弃这个结果后重新执行命令。
    OccupancyYield,
}

impl FreshAdmissionFailure {
    pub(crate) fn into_spawn(self) -> SpawnError {
        match self {
            Self::StopConstraint => SpawnError::StopConstraintUnsatisfiable,
            Self::DownstreamSpeed => SpawnError::DownstreamSpeedUnsatisfiable,
            Self::UnsafeFollower(follower) => SpawnError::UnsafeFollower { follower },
            Self::UnsafeLeader(leader) => SpawnError::UnsafeLeader { leader },
            Self::BranchOriginMissing => SpawnError::BranchOriginMissing,
            // 让出的结果不会返回给调用方。
            Self::OccupancyAlloc | Self::OccupancyYield => SpawnError::OccupancyAllocFailed,
        }
    }

    pub(crate) fn into_replace(self) -> crate::ReplaceError {
        match self {
            Self::StopConstraint => crate::ReplaceError::StopConstraintUnsatisfiable,
            Self::DownstreamSpeed => crate::ReplaceError::DownstreamSpeedUnsatisfiable,
            Self::UnsafeFollower(follower) => crate::ReplaceError::UnsafeFollower { follower },
            Self::UnsafeLeader(leader) => crate::ReplaceError::UnsafeLeader { leader },
            Self::BranchOriginMissing => crate::ReplaceError::BranchOriginMissing,
            Self::OccupancyAlloc | Self::OccupancyYield => {
                crate::ReplaceError::OccupancyAllocFailed
            }
        }
    }
}

/// 速度为 0 视为已经停住。紧急减速度不是有限正数时，无法证明能在给定距离内停住。
/// 红灯到达下界与新生成共用这个判断。
pub(crate) fn can_stop_before(
    speed_mm_s: u32,
    emergency_decel_m_s2: f32,
    distance_mm: u32,
) -> bool {
    can_slow_to_before(speed_mm_s, 0, emergency_decel_m_s2, distance_mm)
}

/// 当前速度已经不高于目标速度时通过。否则要求紧急制动距离不超过剩余房间。
pub(crate) fn can_slow_to_before(
    speed_mm_s: u32,
    target_mm_s: u32,
    emergency_decel_m_s2: f32,
    distance_mm: u32,
) -> bool {
    if speed_mm_s <= target_mm_s {
        return true;
    }
    if !emergency_decel_m_s2.is_finite() || emergency_decel_m_s2 <= 0.0 {
        return false;
    }
    let decel_mm_s2 = f64::from(emergency_decel_m_s2) * 1_000.0;
    let speed = f64::from(speed_mm_s);
    let target = f64::from(target_mm_s);
    let needed_mm = (speed * speed - target * target) / (2.0 * decel_mm_s2);
    needed_mm.is_finite() && needed_mm <= f64::from(distance_mm)
}

fn room_to_edge_end(
    compiled: &super::tables::CompiledRoute,
    lengths: &[u32],
    cursor: usize,
    progress_mm: u32,
    end_hop: usize,
) -> Option<u32> {
    let current = *compiled.edges.get(cursor)?;
    let mut room = lengths.get(current.index())?.saturating_sub(progress_mm);
    for index in (cursor + 1)..=end_hop {
        let edge = *compiled.edges.get(index)?;
        room = room.saturating_add(*lengths.get(edge.index())?);
    }
    Some(room)
}

impl crate::kernel::state::WorldState {
    /// 重叠与裁决已经通过之后，检查当前约束和前后车。失败不提交车辆。
    pub(crate) fn fresh_motion_admission(
        &mut self,
        input: VehicleSpawnInput,
        vehicle_length_mm: u32,
        update_sequence: u32,
    ) -> Result<(), FreshAdmissionFailure> {
        let profile = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(input.profile())
            .expect("未停车校验已经解析过车辆 profile");
        let emergency = profile.emergency_decel();
        let cursor = usize::try_from(input.route_edge_index()).expect("route index fits usize");
        if !self.committed.handoffs.is_empty() {
            let route = self.compiled_route(input.route()).expect("validated route");
            if self.placement_conflicts_with_handoff(
                route,
                cursor,
                input.progress_mm(),
                vehicle_length_mm,
                input.profile(),
                input.initial_speed_mm_s(),
            ) {
                return Err(FreshAdmissionFailure::StopConstraint);
            }
        }
        if let Some(distance_mm) = self.restrictive_stop_mm(
            input.route(),
            input.route_edge_index(),
            input.progress_mm(),
            input.profile(),
        ) && !can_stop_before(input.initial_speed_mm_s(), emergency, distance_mm)
        {
            return Err(FreshAdmissionFailure::StopConstraint);
        }
        if self.downstream_speed_infeasible(
            input.route(),
            cursor,
            input.progress_mm(),
            input.initial_speed_mm_s(),
            emergency,
        ) {
            return Err(FreshAdmissionFailure::DownstreamSpeed);
        }
        if self.yield_occupancy_rebuild() {
            return Err(FreshAdmissionFailure::OccupancyYield);
        }
        self.ensure_current_occupancy()
            .map_err(|_| FreshAdmissionFailure::OccupancyAlloc)?;
        self.derived
            .conflict
            .ensure_downstream_index(&self.committed.conflict)
            .map_err(|_| FreshAdmissionFailure::OccupancyAlloc)?;
        self.ensure_spawn_contenders()?;
        let delta_s = self.binding.config.fixed_delta_time_ms() as f32 / 1_000.0;
        let candidate = preview_vehicle(input, profile, vehicle_length_mm);
        let admission = Admission {
            changes_approaches: self.changes_approaches(NewVehicle {
                state: &candidate,
                update_sequence,
            })?,
            state: candidate,
            profile,
            update_sequence,
            delta_s,
        };
        self.admit_own_motion(&admission)?;
        self.admit_nearest_leader(input, &admission)?;
        self.admit_direct_followers(input, vehicle_length_mm, delta_s)?;
        self.admit_branch_relations(&admission.state)
    }

    /// 旁支前后车和预约持有者能否接受停在此处的 `state`（跟车 §6.6、联合设计 §6.6）。
    ///
    /// 生成、替换和驶离停车共用；调用方已备好当前占用索引，其中没有 `state`。
    pub(super) fn admit_branch_relations(
        &mut self,
        state: &VehicleState,
    ) -> Result<(), FreshAdmissionFailure> {
        let invalid = FreshAdmissionFailure::StopConstraint;
        let read = self.read_view();
        let body = read.body_of(state).ok_or(invalid)?;
        if !read.branch_origin_known(body) {
            return Err(FreshAdmissionFailure::BranchOriginMissing);
        }
        let mut followers = FirstRefused::default();
        let leaders = read
            .check_branch_records(state, &mut followers)
            .ok_or(invalid)?;
        if let Some(leader) = leaders.vehicle() {
            return Err(FreshAdmissionFailure::UnsafeLeader(leader));
        }
        for handle in self.vehicles_before_branches(state, None)? {
            let read = self.read_view();
            let follower = self.vehicle_state(handle).ok_or(invalid)?;
            let body = read.body_of(state).ok_or(invalid)?;
            if !read.stops_behind_branch(&follower, body).ok_or(invalid)? {
                followers.note(self.recorded_sequence(handle).ok_or(invalid)?, handle);
            }
        }
        if let Some(follower) = followers.vehicle() {
            return Err(FreshAdmissionFailure::UnsafeFollower(follower));
        }
        let holders = self.passage_holders_near(state)?;
        let read = self.read_view();
        let reservations = read.conflict_read().committed_reservations();
        let nearby = holders.iter().map(|at| &reservations[*at]);
        let blocked = self.first_blocked_passage(state, nearby).ok_or(invalid)?;
        // 只查附近的预约，结论须与逐份检查相同。
        #[cfg(test)]
        assert_eq!(
            Some(blocked),
            self.first_blocked_passage(state, reservations)
        );
        match blocked {
            None => Ok(()),
            Some(vehicle) => Err(FreshAdmissionFailure::UnsafeFollower(vehicle)),
        }
    }

    /// `state` 停在当前位置会妨碍的预约持有者和为它们腾让的车辆中，更新次序最小的一辆。
    fn first_blocked_passage<'r>(
        &self,
        state: &VehicleState,
        holders: impl IntoIterator<Item = &'r crate::kernel::conflict::ConflictReservation>,
    ) -> Option<Option<VehicleHandle>> {
        let mut blocked = FirstRefused::default();
        let mut known = Some(());
        self.read_view()
            .passages_blocked_by(state, holders, |vehicle| {
                known = known.and_then(|()| {
                    blocked.note(self.recorded_sequence(vehicle)?, vehicle);
                    Some(())
                });
            })?;
        known.map(|()| blocked.vehicle())
    }

    /// 停在此处的 `state` 可能妨碍哪些预约持有者，或者为它们腾让的车辆。返回各预约的下标，依次递增。
    ///
    /// 这些车辆从车头到所需位置的路段都在持有者声明的下游区间以内（联合设计 §6.11）。`state` 要妨碍它们，
    /// 车身或它驶过的分流点须在声明以内或其后不远处；这些车辆已经驶过同一处分流点时，则登记在旁支索引里。
    pub(super) fn passage_holders_near(
        &mut self,
        state: &VehicleState,
    ) -> Result<Vec<usize>, FreshAdmissionFailure> {
        let invalid = FreshAdmissionFailure::StopConstraint;
        let mut holders = Vec::new();
        if self.conflict_read().committed_reservations().is_empty() {
            return Ok(holders);
        }
        self.derived
            .conflict
            .ensure_downstream_index(&self.committed.conflict)
            .map_err(|_| FreshAdmissionFailure::OccupancyAlloc)?;
        let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
        let read = self.read_view();
        let mut bodies = Vec::new();
        push_fallible(
            &mut bodies,
            OccupiedBody {
                route: state.route,
                cursor: state.route_edge_index,
                front_mm: state.progress_mm,
                length_mm: state.length_mm,
            },
        )?;
        let mut spans = Vec::new();
        for (_, point) in read.body_of(state).ok_or(invalid)?.open_points() {
            push_fallible(
                &mut bodies,
                OccupiedBody {
                    route: state.route,
                    cursor: point.hop,
                    front_mm: lengths[point.edge.index()],
                    length_mm: 0,
                },
            )?;
            for record in self.derived.occupancy.branches.past(point.edge) {
                if let Some(index) = read
                    .conflict_read()
                    .committed_reservation_index(record.vehicle)
                {
                    push_fallible(&mut holders, index)?;
                }
                // 它可能在为后面的持有者腾让，车头这时在对方的声明以内。
                let front = self.vehicle_state(record.vehicle).ok_or(invalid)?;
                let edge = *self
                    .route_edges(front.route)
                    .and_then(|edges| edges.get(front.route_edge_index as usize))
                    .ok_or(invalid)?;
                push_fallible(
                    &mut spans,
                    (edge, front.progress_mm.saturating_sub(1), front.progress_mm),
                )?;
            }
        }
        let reach_mm = self.max_rest_reach_mm();
        for body in bodies {
            let windows = std::cell::RefCell::new(&mut spans);
            self.search_upstream(body, reach_mm, true, |_, window, _| {
                push_fallible(
                    &mut windows.borrow_mut(),
                    (
                        window.edge,
                        window.rear_mm.saturating_sub(window.budget_mm),
                        window.body_end_mm,
                    ),
                )?;
                Ok(false)
            })?;
        }
        let mut outcome = Ok(());
        for (edge, from_mm, to_mm) in spans {
            let span = crate::DownstreamInterval::new(edge, from_mm, to_mm.saturating_add(1))
                .ok_or(invalid)?;
            self.conflict_read()
                .visit_committed_claimants(span, |index| {
                    if outcome.is_ok() {
                        outcome = push_fallible(&mut holders, index);
                    }
                });
        }
        outcome?;
        holders.sort_unstable();
        holders.dedup();
        Ok(holders)
    }

    /// 任一车型的车辆停稳时车头到前方车尾的最远距离，或者它的叠放间距，取较大者，另加取整的余量。
    fn max_rest_reach_mm(&mut self) -> u32 {
        if let Some(reach) = self.workspace.occupancy_scratch.rest_reach_mm() {
            return reach;
        }
        let traffic = self.binding.revision.traffic();
        let delta_s = self.binding.config.fixed_delta_time_ms() as f32 / 1_000.0;
        let profiles = traffic
            .entity_counts()
            .count(laneflow_static_contract::EntityKind::VehicleProfile);
        let reach = (0..profiles)
            .filter_map(|raw| {
                traffic
                    .relations()
                    .vehicle_profile(VehicleProfileOrdinal::from_raw(raw))
            })
            .filter_map(|profile| held_approach::rest_window_mm(profile, delta_s))
            // 起不了步的车型不能叠放。
            .chain(
                self.binding
                    .stack_gaps_mm
                    .iter()
                    .filter(|gap| **gap != u32::MAX)
                    .map(|gap| i64::from(*gap)),
            )
            .max()
            .and_then(|window_mm| u32::try_from(window_mm + 2).ok())
            .unwrap_or(u32::MAX);
        self.workspace
            .occupancy_scratch
            .remember_rest_reach_mm(reach);
        reach
    }

    /// `leader` 已驶过、还没有全部让开的各处分流点上游 `reach_mm` 以内的活动车辆。
    ///
    /// `reach_mm` 为空时取任一车型的最远跟车窗。
    fn vehicles_before_branches(
        &mut self,
        leader: &VehicleState,
        reach_mm: Option<u32>,
    ) -> Result<Vec<VehicleHandle>, FreshAdmissionFailure> {
        let route = self
            .compiled_route(leader.route)
            .ok_or(FreshAdmissionFailure::StopConstraint)?;
        if route.diverges.is_empty() {
            return Ok(Vec::new());
        }
        let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
        let body = self
            .read_view()
            .body_of(leader)
            .ok_or(FreshAdmissionFailure::StopConstraint)?;
        let mut ends = Vec::new();
        for (_, point) in body.open_points() {
            push_fallible(
                &mut ends,
                OccupiedBody {
                    route: leader.route,
                    cursor: point.hop,
                    front_mm: lengths[point.edge.index()],
                    length_mm: 0,
                },
            )?;
        }
        let mut found = Vec::new();
        for end in ends {
            let reach_mm = match reach_mm {
                Some(reach_mm) => reach_mm,
                None => self.max_follower_bumper_mm(),
            };
            let upstream =
                self.search_upstream(end, reach_mm, false, |occupancy, window, found| {
                    collect_follower_window(
                        occupancy,
                        window.edge,
                        window.rear_mm.saturating_sub(window.budget_mm),
                        window.rear_mm,
                        found,
                    )?;
                    Ok(false)
                })?;
            for handle in upstream {
                if handle != leader.handle
                    && self
                        .vehicle_state(handle)
                        .is_some_and(|state| state.status == VehicleStatus::Active)
                {
                    push_recheck(&mut found, handle)?;
                }
            }
        }
        Ok(found)
    }

    /// 生成、替换与驶出都须证明车身未占用横移保护，且能在前方保护入口前留足停车间距。
    pub(super) fn placement_conflicts_with_handoff(
        &self,
        route: &super::tables::CompiledRoute,
        cursor: usize,
        front: u32,
        length: u32,
        profile: VehicleProfileOrdinal,
        speed_mm_s: u32,
    ) -> bool {
        if self.committed.handoffs.is_empty() {
            return false;
        }
        let mut overlaps = false;
        let walked = for_each_admission_interval(
            self.binding.revision.traffic().lane_lengths_millimetres(),
            &route.edges,
            cursor,
            front,
            length,
            |edge, lo, hi| {
                overlaps |= self.committed.handoffs.iter().any(|h| {
                    h.protections.iter().any(|p| {
                        p.edge == edge
                            && lo < p.end_mm
                            && (hi > p.start_mm || (lo == hi && hi == p.start_mm))
                    })
                });
            },
        );
        if walked.is_none() || overlaps {
            return true;
        }
        let Some(room_mm) = super::handoff::execution::reservation_distance(
            self.committed.handoffs.iter(),
            route,
            None,
            cursor,
            front,
        ) else {
            return false;
        };
        let Some(profile) = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(profile)
        else {
            return true;
        };
        let required = super::handoff::braking::service_stop_distance_um(
            speed_mm_s,
            self.binding.config.fixed_delta_time_ms(),
            profile.comfort_decel(),
            profile.min_gap_mm(),
        );
        // 即使车型允许零间距，前杠触及入口也已经占用该毫米。
        room_mm == 0 || required.is_none_or(|um| um > u64::from(room_mm) * 1_000)
    }

    /// 已有车这一拍够得到的冲突区。世代或序号对不上就整份重数。
    /// 生成成功后不把新车补进旧名单再标成有效；下次生成重新数。
    pub(crate) fn ensure_spawn_contenders(&mut self) -> Result<(), FreshAdmissionFailure> {
        #[cfg(any(test, feature = "placement-fixtures"))]
        REBUILD_SCANS.with(|cell| cell.set(0));
        let source = ContenderBuilt {
            generation: self.binding.world_generation,
            sequence: self.committed.observation_state_sequence,
        };
        if self.derived.spawn_contenders.built_for == Some(source) {
            return Ok(());
        }
        self.rebuild_spawn_contenders()?;
        self.derived.spawn_contenders.built_for = Some(source);
        Ok(())
    }

    pub(crate) fn invalidate_spawn_contenders(&mut self) {
        self.derived.spawn_contenders.invalidate();
    }

    /// 没有冲突或排队、名单里也没有申请者时，只把序号推到这次提交。
    /// 否则只撤掉并重算受影响的旧车。预留失败就整份作废，不把半份标成当前。
    pub(crate) fn note_inserted_vehicle(
        &mut self,
        handle: VehicleHandle,
        previous: crate::ObservationStateSequence,
        update_sequence: u32,
    ) {
        let previous_source = ContenderBuilt {
            generation: self.binding.world_generation,
            sequence: previous,
        };
        if self.derived.spawn_contenders.built_for != Some(previous_source) {
            self.invalidate_spawn_contenders();
            return;
        }
        // 按需模式读格点时按 live 序号归约；生成追加到 live 序尾，这里把序号表补齐。
        if self.derived.spawn_contenders.lazy_cells
            && !self
                .derived
                .live_order_index
                .ensure(&self.committed.live_order, self.committed.vehicles.len())
        {
            self.invalidate_spawn_contenders();
            return;
        }
        let route_needs_admission = self
            .vehicle_state(handle)
            .is_some_and(|state| self.route_needs_contender(state.route));
        if (route_needs_admission || self.cache_has_contender())
            && self
                .refresh_contender_cache(handle, update_sequence)
                .is_err()
        {
            self.invalidate_spawn_contenders();
            return;
        }
        self.derived.spawn_contenders.built_for = Some(ContenderBuilt {
            generation: self.binding.world_generation,
            sequence: self.committed.observation_state_sequence,
        });
    }

    /// 把接近名单留成空的，并标成推进世代之前的当前序号。
    ///
    /// 测试用它把「只对过观测序号」从真实切换里拆出来。名单容量和空单元格都像
    /// 刚建好的一样，所以复用时会当成这一拍没有申请者。世代耗尽时返回 `false`，
    /// 已提交世界不变。
    #[cfg(feature = "placement-fixtures")]
    pub(crate) fn detach_contender_cache_generation_for_test(&mut self) -> bool {
        let Some(next_generation) = self.binding.world_generation.checked_next() else {
            return false;
        };
        let zone_count = usize::try_from(
            self.binding
                .revision
                .traffic()
                .entity_counts()
                .count(laneflow_static_contract::EntityKind::ConflictZone),
        )
        .unwrap_or(0);
        let cell_count = self.read_view().conflict_read().cell_len();
        let waiting_count = usize::try_from(
            self.binding
                .revision
                .traffic()
                .entity_counts()
                .count(laneflow_static_contract::EntityKind::WaitingZone),
        )
        .unwrap_or(0);
        self.derived.spawn_contenders.best.clear();
        self.derived.spawn_contenders.cell_sources.heads.clear();
        self.derived.spawn_contenders.cell_sources.clear_nodes();
        self.derived.spawn_contenders.waiting_entrants.clear();
        self.derived.spawn_contenders.owners.clear();
        self.derived.spawn_contenders.lazy_cells = false;
        if let Some(index) = self.derived.spawn_contenders.recheck_index_mut() {
            index.linked = false;
        }
        self.derived
            .spawn_contenders
            .best
            .resize_with(zone_count, Vec::new);
        self.derived
            .spawn_contenders
            .cell_sources
            .heads
            .resize(cell_count, NO_LINK);
        self.derived
            .spawn_contenders
            .waiting_entrants
            .resize_with(waiting_count, Vec::new);
        self.derived.spawn_contenders.built_for = Some(ContenderBuilt {
            generation: self.binding.world_generation,
            sequence: self.committed.observation_state_sequence,
        });
        self.binding.world_generation = next_generation;
        true
    }

    #[cfg(feature = "placement-fixtures")]
    pub(crate) fn force_rebuild_contenders_for_test(&mut self) {
        self.invalidate_spawn_contenders();
        let _ = self.ensure_spawn_contenders();
    }

    #[cfg(feature = "placement-fixtures")]
    pub(crate) fn contender_fingerprint_for_test(&mut self) -> Vec<(u32, u32, u32, u32)> {
        let filled = self.materialize_all();
        self.materialized(filled)
            .expect("deferred contenders materialize for the fingerprint");
        let mut rows = Vec::new();
        for (zone, list) in self.derived.spawn_contenders.best.iter().enumerate() {
            for contender in list {
                rows.push((
                    u32::try_from(zone).unwrap_or(u32::MAX),
                    contender.vehicle.index(),
                    contender.rank.update_sequence(),
                    0,
                ));
            }
        }
        for (zone, list) in self
            .derived
            .spawn_contenders
            .waiting_entrants
            .iter()
            .enumerate()
        {
            for entrant in list {
                rows.push((
                    u32::try_from(zone).unwrap_or(u32::MAX),
                    entrant.vehicle.index(),
                    entrant.update_sequence,
                    entrant.approach_mm.saturating_add(1),
                ));
            }
        }
        rows
    }

    #[cfg(feature = "placement-fixtures")]
    pub(crate) fn contender_cells_for_test(&self) -> Vec<String> {
        let read = self.read_view();
        (0..self.derived.spawn_contenders.cell_sources.heads.len())
            .filter_map(|index| {
                let address = read.conflict_read().cell_address(index)?;
                match read.contender_cell(index, address) {
                    Ok(Some(cell)) if cell.occupied() => Some(format!("{index}:{cell:?}")),
                    Ok(_) => None,
                    Err(()) => Some(format!("{index}:unproven")),
                }
            })
            .collect()
    }

    fn admission_clocks(
        &self,
        state: &VehicleState,
        hop: u32,
        occurrence_index: u32,
    ) -> (u64, Option<u64>) {
        let stored = self
            .committed
            .conflict_eligibility
            .get(state.handle.index() as usize)
            .copied()
            .flatten();
        // 正式步进把新资格记在下一拍。名单预览漏记时也用下一拍，不能和刚记下的车挤在同一拍。
        let first = stored
            .and_then(|item| item.tick_if_same_passage(state.route, hop, occurrence_index))
            .unwrap_or_else(|| self.committed.tick_index.saturating_add(1));
        let waiting = state
            .waiting_membership
            .map(|member| member.admission_sequence);
        (first, waiting)
    }

    fn route_needs_contender(&self, route: crate::RouteHandle) -> bool {
        self.compiled_route(route)
            .is_some_and(|compiled| !compiled.conflicts.is_empty() || !compiled.waiting.is_empty())
    }

    fn cache_has_contender(&self) -> bool {
        // 按需模式下未求值的格点可能有 owner，按有处理：刷新总是正确的，只是多做一次。
        self.derived.spawn_contenders.lazy_cells
            || self
                .derived
                .spawn_contenders
                .best
                .iter()
                .any(|list| !list.is_empty())
            || self
                .derived
                .spawn_contenders
                .cell_sources
                .heads
                .iter()
                .any(|head| *head != NO_LINK)
            || self
                .derived
                .spawn_contenders
                .waiting_entrants
                .iter()
                .any(|entrants| !entrants.is_empty())
    }

    fn rebuild_spawn_contenders(&mut self) -> Result<(), FreshAdmissionFailure> {
        let zone_count = usize::try_from(
            self.binding
                .revision
                .traffic()
                .entity_counts()
                .count(laneflow_static_contract::EntityKind::ConflictZone),
        )
        .unwrap_or(0);
        let cell_count = self.read_view().conflict_read().cell_len();
        let waiting_count = usize::try_from(
            self.binding
                .revision
                .traffic()
                .entity_counts()
                .count(laneflow_static_contract::EntityKind::WaitingZone),
        )
        .unwrap_or(0);
        self.derived.spawn_contenders.invalidate();
        self.derived.spawn_contenders.lazy_cells = false;
        if let Some(deferred) = self.derived.spawn_contenders.deferred_mut() {
            deferred.remaining = 0;
        }
        self.derived.spawn_contenders.owners.clear();
        self.reset_route_contenders();
        if self.clear_touched_tables(zone_count, cell_count, waiting_count)? {
            return self.fill_spawn_contenders(cell_count);
        }
        self.derived.spawn_contenders.best.clear();
        self.derived.spawn_contenders.cell_sources.heads.clear();
        self.derived.spawn_contenders.cell_sources.clear_nodes();
        if self.derived.spawn_contenders.waiting_entrants.len() > waiting_count {
            self.derived
                .spawn_contenders
                .waiting_entrants
                .truncate(waiting_count);
        }
        contender_reserve(
            &mut self.derived.spawn_contenders.best,
            zone_count,
            AdmissionReserve::Best,
        )?;
        contender_reserve(
            &mut self.derived.spawn_contenders.cell_sources.heads,
            cell_count,
            AdmissionReserve::Cell,
        )?;
        let waiting_missing =
            waiting_count.saturating_sub(self.derived.spawn_contenders.waiting_entrants.len());
        contender_reserve(
            &mut self.derived.spawn_contenders.waiting_entrants,
            waiting_missing,
            AdmissionReserve::Waiting,
        )?;
        self.derived
            .spawn_contenders
            .best
            .resize_with(zone_count, Vec::new);
        for list in &mut self.derived.spawn_contenders.best {
            list.clear();
        }
        self.derived
            .spawn_contenders
            .cell_sources
            .heads
            .resize(cell_count, NO_LINK);
        self.derived
            .spawn_contenders
            .waiting_entrants
            .resize(waiting_count, Vec::new());
        for entrants in &mut self.derived.spawn_contenders.waiting_entrants {
            entrants.clear();
        }
        if let Some(scratch) = self.derived.spawn_contenders.scratch.first_mut() {
            let touched = &mut scratch.touched;
            touched.zones.clear();
            touched.waiting.clear();
            touched.cells.clear();
            touched.complete = true;
        }
        self.fill_spawn_contenders(cell_count)
    }

    /// 表的尺寸没变、上一份名单的写入都记下了：只清写过的表项，返回 `true`。
    /// 三张表的预留注入点与整表清理相同。
    fn clear_touched_tables(
        &mut self,
        zone_count: usize,
        cell_count: usize,
        waiting_count: usize,
    ) -> Result<bool, FreshAdmissionFailure> {
        let contenders = &mut self.derived.spawn_contenders;
        if contenders.best.len() != zone_count
            || contenders.cell_sources.heads.len() != cell_count
            || contenders.waiting_entrants.len() != waiting_count
            || !contenders
                .scratch
                .first()
                .is_some_and(|scratch| scratch.touched.complete)
        {
            return Ok(false);
        }
        contender_reserve(&mut contenders.best, 0, AdmissionReserve::Best)?;
        contender_reserve(
            &mut contenders.cell_sources.heads,
            0,
            AdmissionReserve::Cell,
        )?;
        contender_reserve(
            &mut contenders.waiting_entrants,
            0,
            AdmissionReserve::Waiting,
        )?;
        let Some(scratch) = contenders.scratch.first_mut() else {
            return Ok(false);
        };
        let touched = &mut scratch.touched;
        // 与整表清理相同：名单缓冲区释放，格点回到空值。
        for zone in touched.zones.drain(..) {
            if let Some(list) = contenders.best.get_mut(zone as usize) {
                *list = Vec::new();
            }
        }
        for zone in touched.waiting.drain(..) {
            if let Some(list) = contenders.waiting_entrants.get_mut(zone as usize) {
                *list = Vec::new();
            }
        }
        for cell in touched.cells.drain(..) {
            if let Some(head) = contenders.cell_sources.heads.get_mut(cell as usize) {
                *head = NO_LINK;
            }
        }
        contenders.cell_sources.clear_nodes();
        #[cfg(any(test, feature = "placement-fixtures"))]
        {
            TOUCHED_CLEARS.with(|cell| cell.set(cell.get().saturating_add(1)));
            assert!(
                contenders.best.iter().all(Vec::is_empty)
                    && contenders.waiting_entrants.iter().all(Vec::is_empty)
                    && contenders
                        .cell_sources
                        .heads
                        .iter()
                        .all(|head| *head == NO_LINK),
                "clearing the touched entries must empty every table"
            );
        }
        Ok(true)
    }

    /// 表已清空：标出求值集合，立即求值其中的车，其余近门车按路线延后。
    fn fill_spawn_contenders(&mut self, cell_count: usize) -> Result<(), FreshAdmissionFailure> {
        let live_count = self.committed.live_order.len();
        #[cfg(any(test, feature = "placement-fixtures"))]
        {
            REBUILD_SCANS.with(|cell| cell.set(0));
            REBUILD_PREVIEWS.with(|cell| cell.set(0));
        }
        let mut reach_mask = std::mem::take(&mut self.derived.spawn_contenders.reach_mask);
        let mut near = self
            .derived
            .spawn_contenders
            .deferred_mut()
            .map(|deferred| std::mem::take(&mut deferred.staging))
            .unwrap_or_default();
        let masked = self.mark_reach_sources(&mut reach_mask, &mut near);
        let lazy = masked && self.prepare_lazy_cells(cell_count);
        // 缓存有效的近门车按路线延后求值；做不到时照常标进求值集合。
        let zone_count = self.derived.spawn_contenders.best.len();
        if !(lazy && self.prepare_deferred(&reach_mask, &near, zone_count)) {
            for (vehicle, _) in &near {
                let slot = vehicle.index() as usize;
                if let Some(word) = reach_mask.get_mut(slot / 64) {
                    *word |= 1u64 << (slot % 64);
                }
            }
        }
        near.clear();
        if let Some(deferred) = self.derived.spawn_contenders.deferred_mut() {
            deferred.staging = near;
        }
        let scanned = if lazy {
            self.add_masked_contenders(&reach_mask)
        } else {
            self.add_live_contenders(live_count, masked.then_some(&reach_mask))
        };
        self.derived.spawn_contenders.reach_mask = reach_mask;
        scanned?;
        self.derived.spawn_contenders.lazy_cells = lazy;
        for entrants in &mut self.derived.spawn_contenders.waiting_entrants {
            sort_waiting_entrants(entrants)?;
        }
        Ok(())
    }

    /// 按 `live_order` 逐辆写入名单。给了 `reach_mask` 时，位图外的车只记格点，不预览。
    fn add_live_contenders(
        &mut self,
        live_count: usize,
        reach_mask: Option<&Vec<u64>>,
    ) -> Result<(), FreshAdmissionFailure> {
        for sequence in 0..live_count {
            #[cfg(any(test, feature = "placement-fixtures"))]
            REBUILD_SCANS.with(|cell| cell.set(cell.get().saturating_add(1)));
            let Ok(update_sequence) = u32::try_from(sequence) else {
                return Err(FreshAdmissionFailure::OccupancyAlloc);
            };
            let Some(handle) = self.committed.live_order.get(sequence).copied() else {
                return Err(FreshAdmissionFailure::StopConstraint);
            };
            let slot = handle.index() as usize;
            let may_reach = reach_mask.is_none_or(|mask| {
                mask.get(slot / 64)
                    .is_some_and(|word| word & (1u64 << (slot % 64)) != 0)
            });
            self.add_spawn_contender(handle, update_sequence, may_reach)?;
        }
        Ok(())
    }

    /// 按需模式只处理求值集合里的车：按槽位位图逐辆预览并写全部贡献，其余车不访问。
    /// 名单各表的归约都以 live 序号为键，与处理顺序无关。
    fn add_masked_contenders(&mut self, reach_mask: &[u64]) -> Result<(), FreshAdmissionFailure> {
        for (word_index, word) in reach_mask.iter().copied().enumerate() {
            let mut bits = word;
            while bits != 0 {
                let slot = word_index * 64 + bits.trailing_zeros() as usize;
                bits &= bits - 1;
                #[cfg(any(test, feature = "placement-fixtures"))]
                REBUILD_SCANS.with(|cell| cell.set(cell.get().saturating_add(1)));
                let Some(handle) = self
                    .committed
                    .vehicles
                    .get(slot)
                    .and_then(|vehicle| vehicle.state)
                    .map(|state| state.handle)
                else {
                    continue;
                };
                let Some(Some(update_sequence)) = self
                    .derived
                    .live_order_index
                    .prepared_rank(&self.committed.live_order, handle)
                else {
                    return Err(FreshAdmissionFailure::StopConstraint);
                };
                self.add_spawn_contender(handle, update_sequence, true)?;
            }
        }
        Ok(())
    }

    /// 准备按需模式：live 序号表盖住当前 live 序，清空已求值格点。预留失败返回
    /// `false`，调用方逐辆写格点。
    fn prepare_lazy_cells(&mut self, cell_count: usize) -> bool {
        if admission_reserve_denied(AdmissionReserve::ReachMask)
            || !self
                .derived
                .live_order_index
                .ensure(&self.committed.live_order, self.committed.vehicles.len())
        {
            return false;
        }
        let Some(lazy) = self.derived.spawn_contenders.ensure_lazy() else {
            return false;
        };
        let words = cell_count.div_ceil(64);
        lazy.values.clear();
        lazy.evaluated.clear();
        if lazy.evaluated.try_reserve(words).is_err() {
            return false;
        }
        lazy.evaluated.resize(words, 0);
        true
    }

    /// 把不在求值集合里的近门车按路线槽位做计数排序，进入延后求值。预留失败返回
    /// `false`，调用方照常立即求值这些车。
    fn prepare_deferred(
        &mut self,
        mask: &[u64],
        near: &[(VehicleHandle, u32)],
        zone_count: usize,
    ) -> bool {
        let routes = self.committed.routes.len();
        if admission_reserve_denied(AdmissionReserve::Deferred) {
            return false;
        }
        let Some(deferred) = self.derived.spawn_contenders.ensure_scratch_deferred() else {
            return false;
        };
        let in_mask = |vehicle: VehicleHandle| {
            let slot = vehicle.index() as usize;
            mask.get(slot / 64)
                .is_some_and(|word| word & (1u64 << (slot % 64)) != 0)
        };
        deferred.remaining = 0;
        deferred.route_offsets.clear();
        deferred.vehicles.clear();
        deferred.materialized.clear();
        deferred.complete_zones.clear();
        let deferrable = near
            .iter()
            .filter(|(vehicle, _)| !in_mask(*vehicle))
            .count();
        let Ok(count) = u32::try_from(deferrable) else {
            return false;
        };
        if deferred.route_offsets.try_reserve(routes + 1).is_err()
            || deferred.vehicles.try_reserve(deferrable).is_err()
            || deferred
                .materialized
                .try_reserve(routes.div_ceil(64))
                .is_err()
            || deferred
                .complete_zones
                .try_reserve(zone_count.div_ceil(64))
                .is_err()
        {
            return false;
        }
        deferred.route_offsets.resize(routes + 1, 0);
        deferred.materialized.resize(routes.div_ceil(64), 0);
        deferred.complete_zones.resize(zone_count.div_ceil(64), 0);
        deferred
            .vehicles
            .resize(deferrable, VehicleHandle::new(u32::MAX, 0));
        // 计数，转成起点，按起点放置，最后右移一位得到区间边界。
        for (vehicle, route) in near {
            if in_mask(*vehicle) {
                continue;
            }
            let Some(count) = deferred.route_offsets.get_mut(*route as usize) else {
                return false;
            };
            *count += 1;
        }
        let mut start = 0u32;
        for count in deferred.route_offsets.iter_mut().take(routes) {
            let here = *count;
            *count = start;
            start += here;
        }
        for (vehicle, route) in near {
            if in_mask(*vehicle) {
                continue;
            }
            let cursor = &mut deferred.route_offsets[*route as usize];
            deferred.vehicles[*cursor as usize] = *vehicle;
            *cursor += 1;
        }
        deferred.route_offsets.copy_within(0..routes, 1);
        deferred.route_offsets[0] = 0;
        deferred.remaining = count;
        true
    }

    /// 求值一辆延后的车：写全部贡献并标进求值集合，之后读格点不再从 frontier 并入它。
    fn evaluate_deferred(&mut self, handle: VehicleHandle) -> Result<(), FreshAdmissionFailure> {
        if self.vehicle_state(handle).is_none() {
            return Ok(());
        }
        let slot = handle.index() as usize;
        let mask = &self.derived.spawn_contenders.reach_mask;
        if mask
            .get(slot / 64)
            .is_some_and(|word| word & (1u64 << (slot % 64)) != 0)
        {
            return Ok(());
        }
        let Some(Some(update_sequence)) = self
            .derived
            .live_order_index
            .prepared_rank(&self.committed.live_order, handle)
        else {
            return Err(FreshAdmissionFailure::StopConstraint);
        };
        #[cfg(any(test, feature = "placement-fixtures"))]
        DEFERRED_EVALUATIONS.with(|cell| cell.set(cell.get().saturating_add(1)));
        self.add_spawn_contender(handle, update_sequence, true)?;
        let mask = &mut self.derived.spawn_contenders.reach_mask;
        if mask.len() <= slot / 64 {
            contender_reserve(mask, slot / 64 + 1 - mask.len(), AdmissionReserve::Refresh)?;
            mask.resize(slot / 64 + 1, 0);
        }
        mask[slot / 64] |= 1u64 << (slot % 64);
        Ok(())
    }

    /// 物化路线槽位 `route`：求值这条路线上全部延后的车。
    fn materialize_route(&mut self, route: usize) -> Result<(), FreshAdmissionFailure> {
        let Some(deferred) = self.derived.spawn_contenders.deferred() else {
            return Ok(());
        };
        if deferred.remaining == 0
            || deferred
                .materialized
                .get(route / 64)
                .is_none_or(|word| word & (1u64 << (route % 64)) != 0)
        {
            return Ok(());
        }
        let (Some(start), Some(end)) = (
            deferred.route_offsets.get(route).copied(),
            deferred.route_offsets.get(route + 1).copied(),
        ) else {
            return Ok(());
        };
        for index in start..end {
            let Some(handle) = self
                .derived
                .spawn_contenders
                .deferred()
                .and_then(|deferred| deferred.vehicles.get(index as usize).copied())
            else {
                return Err(FreshAdmissionFailure::StopConstraint);
            };
            self.evaluate_deferred(handle)?;
        }
        if let Some(deferred) = self.derived.spawn_contenders.deferred_mut() {
            deferred.materialized[route / 64] |= 1u64 << (route % 64);
            deferred.remaining = deferred.remaining.saturating_sub(end - start);
        }
        Ok(())
    }

    /// 物化全部延后的车。
    pub(crate) fn materialize_all(&mut self) -> Result<(), FreshAdmissionFailure> {
        let routes = self
            .derived
            .spawn_contenders
            .deferred()
            .map_or(0, |deferred| deferred.route_offsets.len().saturating_sub(1));
        let mut route = 0usize;
        while route < routes && self.derived.spawn_contenders.has_deferred() {
            self.materialize_route(route)?;
            route += 1;
        }
        if let Some(deferred) = self.derived.spawn_contenders.deferred_mut() {
            deferred.remaining = 0;
        }
        Ok(())
    }

    /// 物化经过冲突区 `zone` 的全部路线，使它的申请者名单完整。「冲突区 → 路线」不可用
    /// 时物化全部，并把求值的车数记作重建这张表的欠账。
    fn materialize_zone(&mut self, zone: usize) -> Result<(), FreshAdmissionFailure> {
        if self.derived.spawn_contenders.zone_complete(zone) {
            return Ok(());
        }
        if !self.zone_routes_ready() {
            let before = self
                .derived
                .spawn_contenders
                .deferred()
                .map_or(0, |deferred| deferred.remaining);
            self.materialize_all()?;
            if let Some(deferred) = self.derived.spawn_contenders.deferred_mut() {
                deferred.zone_debt = deferred.zone_debt.saturating_add(u64::from(before));
            }
            return Ok(());
        }
        let (start, end) = {
            let Some(deferred) = self.derived.spawn_contenders.deferred() else {
                return Ok(());
            };
            match (
                deferred.zone_offsets.get(zone).copied(),
                deferred.zone_offsets.get(zone + 1).copied(),
            ) {
                (Some(start), Some(end)) => (start, end),
                _ => return Err(FreshAdmissionFailure::StopConstraint),
            }
        };
        for index in start..end {
            let Some(route) = self
                .derived
                .spawn_contenders
                .deferred()
                .and_then(|deferred| deferred.zone_routes.get(index as usize).copied())
            else {
                return Err(FreshAdmissionFailure::StopConstraint);
            };
            self.materialize_route(route as usize)?;
        }
        if let Some(deferred) = self.derived.spawn_contenders.deferred_mut()
            && let Some(word) = deferred.complete_zones.get_mut(zone / 64)
        {
            *word |= 1u64 << (zone % 64);
        }
        Ok(())
    }

    #[cfg(all(test, feature = "placement-fixtures"))]
    pub(crate) fn materialize_zone_for_test(
        &mut self,
        zone: usize,
    ) -> Result<(), FreshAdmissionFailure> {
        self.materialize_zone(zone)
    }

    /// 物化路线经过车身所在边的车，供车身复核查找。「边 → 路线」不可用时物化全部，
    /// 并按每条路线平均边数折算成逐区扫描的欠账。
    fn materialize_body_routes(
        &mut self,
        body: &[crate::DownstreamInterval],
    ) -> Result<(), FreshAdmissionFailure> {
        if !self.derived.spawn_contenders.has_deferred() {
            return Ok(());
        }
        if !self.edge_routes_ready() {
            let before = self
                .derived
                .spawn_contenders
                .deferred()
                .map_or(0, |deferred| deferred.remaining);
            self.materialize_all()?;
            let per_route = self
                .committed
                .live_route_edge_occurrence_count
                .div_ceil(u64::from(self.committed.live_route_count.max(1)));
            if let Some(index) = self.derived.spawn_contenders.recheck_index_mut() {
                index.scan_debt = index
                    .scan_debt
                    .saturating_add(u64::from(before).saturating_mul(per_route));
            }
            return Ok(());
        }
        for interval in body {
            let edge = interval.edge().index();
            let (start, end) = {
                let Some(index) = self.derived.spawn_contenders.recheck_index() else {
                    return Ok(());
                };
                match (
                    index.edge_offsets.get(edge).copied(),
                    index.edge_offsets.get(edge + 1).copied(),
                ) {
                    (Some(start), Some(end)) => (start, end),
                    _ => continue,
                }
            };
            for position in start..end {
                let Some(route) = self
                    .derived
                    .spawn_contenders
                    .recheck_index()
                    .and_then(|index| index.edge_routes.get(position as usize).copied())
                else {
                    return Err(FreshAdmissionFailure::StopConstraint);
                };
                self.materialize_route(route as usize)?;
            }
        }
        Ok(())
    }

    /// 物化失败时名单整份作废，错误照常返回给这次准入。
    pub(crate) fn materialized<T>(
        &mut self,
        result: Result<T, FreshAdmissionFailure>,
    ) -> Result<T, FreshAdmissionFailure> {
        if result.is_err() {
            self.invalidate_spawn_contenders();
        }
        result
    }

    /// 在名单完整的前提下执行只读计算 `read`。计算中读到未物化的名单时记下缺口，
    /// 补物化后重算；第二次仍有缺口就物化全部。只读计算没有可见副作用，重算的结果
    /// 就是名单完整时的结果（设计 9.4 节）。
    pub(crate) fn read_complete<T>(
        &mut self,
        read: impl Fn(&Self) -> T,
    ) -> Result<T, FreshAdmissionFailure> {
        if !self.derived.spawn_contenders.has_deferred() {
            return Ok(read(self));
        }
        let mut attempt = 0u8;
        loop {
            self.derived.spawn_contenders.clear_misses();
            let result = read(self);
            let gap = self.derived.spawn_contenders.take_gap();
            let filled = match gap {
                None => return Ok(result),
                Some(DeferredGap::Zones(zones)) if attempt == 0 => {
                    let mut filled = Ok(());
                    for zone in zones {
                        filled = self.materialize_zone(zone);
                        if filled.is_err() {
                            break;
                        }
                    }
                    filled
                }
                Some(_) => self.materialize_all(),
            };
            self.materialized(filled)?;
            attempt = attempt.saturating_add(1);
        }
    }

    /// 在 `mask` 里标出失效名单和本窗生命周期增量中仍然有效的车，已发布近门集合里
    /// 仍是 Active 的车连同路线槽位记进 `near`（不标位图）。
    ///
    /// 这一拍可能够到门的车都在两者之中（`traffic-runtime-contender-frontier.md`
    /// 第 3 节）。没有证明时窗或路权策略、frontier 未发布或世界身份不符、位图预留
    /// 失败时返回 `false`，调用方逐辆预览。`near` 预留失败的车直接标进位图。
    fn mark_reach_sources(
        &self,
        mask: &mut Vec<u64>,
        near: &mut Vec<(VehicleHandle, u32)>,
    ) -> bool {
        if full_contender_rebuild()
            || self.binding.policy_binding.horizon().is_none()
            || self.read_view().policy().is_none()
        {
            return false;
        }
        let words = self.committed.vehicles.len().div_ceil(64);
        mask.clear();
        if admission_reserve_denied(AdmissionReserve::ReachMask) || mask.try_reserve(words).is_err()
        {
            return false;
        }
        mask.resize(words, 0);
        self.workspace
            .frontier_maintenance
            .for_each_published_source(
                self.binding.world_id,
                self.binding.world_generation,
                |vehicle, is_near| {
                    let Some(state) = self.vehicle_state(vehicle) else {
                        return;
                    };
                    if is_near
                        && state.status == VehicleStatus::Active
                        && near.try_reserve(1).is_ok()
                    {
                        near.push((vehicle, state.route.index()));
                        return;
                    }
                    let slot = vehicle.index() as usize;
                    if let Some(word) = mask.get_mut(slot / 64) {
                        *word |= 1u64 << (slot % 64);
                    }
                },
            )
    }

    /// 沿这辆车自己的路线记下证明时窗内的格点到达，以及这一拍预览会申请的第一处冲突。
    /// `may_reach` 为假时这辆车这一拍够不到门，只记格点，不做运动预览。
    /// 分配失败返回 [`FreshAdmissionFailure::OccupancyAlloc`]。材料不齐不能当成停不住。
    fn add_spawn_contender(
        &mut self,
        handle: VehicleHandle,
        update_sequence: u32,
        may_reach: bool,
    ) -> Result<(), FreshAdmissionFailure> {
        let Some(state) = self.vehicle_state(handle) else {
            return Ok(());
        };
        if state.status != VehicleStatus::Active || !self.route_needs_contender(state.route) {
            return Ok(());
        }
        let Some(profile) = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(state.profile)
        else {
            return Err(FreshAdmissionFailure::StopConstraint);
        };
        let preview_next = if may_reach {
            #[cfg(any(test, feature = "placement-fixtures"))]
            REBUILD_PREVIEWS.with(|cell| cell.set(cell.get().saturating_add(1)));
            let delta_s = self.binding.config.fixed_delta_time_ms() as f32 / 1_000.0;
            let Some(preview) = self
                .read_view()
                .preview_active_vehicle_with_waiting_stop(state, delta_s, None, None)
            else {
                return Err(FreshAdmissionFailure::StopConstraint);
            };
            Some(preview.next.apply(state))
        } else {
            None
        };
        let notes = self.contender_notes(
            &state,
            update_sequence,
            preview_next,
            profile.max_accel(),
            profile.emergency_decel(),
            profile.min_gap_mm(),
        );
        if take_note_alloc() {
            return Err(FreshAdmissionFailure::OccupancyAlloc);
        }
        let Some(notes) = notes else {
            return Err(FreshAdmissionFailure::StopConstraint);
        };
        self.apply_contender_notes(handle, update_sequence, notes)
    }

    fn contender_notes(
        &self,
        state: &VehicleState,
        update_sequence: u32,
        preview_next: Option<VehicleState>,
        max_accel: f32,
        emergency_decel: f32,
        min_gap_mm: u32,
    ) -> Option<ContenderNotes> {
        let _ = take_note_alloc();
        let horizon = self.binding.policy_binding.horizon();
        let prepared = match horizon {
            Some(horizon_ms) => Some(PreparedApproachEta::new(
                state.carry_um,
                state.speed_mm_s,
                max_accel,
                horizon_ms,
            )?),
            None => None,
        };
        let first_possible = if state.progress_mm == 0 && state.carry_um == 0 {
            state.route_edge_index.saturating_sub(1)
        } else {
            state.route_edge_index
        };
        let (cells, reached, waiting) = (|| {
            let read = self.read_view();
            let compiled = read.compiled_route(state.route)?;
            let lengths = read.binding.revision.traffic().lane_lengths_millimetres();
            let mut cells = Vec::new();
            let mut signal = None;
            if let (Some(prepared), Some(horizon_ms)) = (prepared, horizon) {
                let first = compiled.conflicts.partition_point(|occurrence| {
                    (
                        occurrence.entry.route_edge_index,
                        occurrence.entry.progress_mm,
                    ) < (state.route_edge_index, state.progress_mm)
                });
                for occurrence in &compiled.conflicts[first..] {
                    let Some(distance_mm) = finite_entry_distance(compiled, state, occurrence)
                    else {
                        continue;
                    };
                    let kinematic = prepared.lower_bound(u64::from(distance_mm));
                    if kinematic == ApproachEstimate::OutsideHorizon {
                        break;
                    }
                    let signal = signal.get_or_insert_with(|| {
                        PreparedSignalApproach::new(read, state, emergency_decel)
                    });
                    let estimate = signal.apply(kinematic, distance_mm, horizon_ms);
                    if estimate != ApproachEstimate::OutsideHorizon {
                        note_reserve(&mut cells, 1)?;
                        cells.push(ApproachNote {
                            address: occurrence.address(),
                            estimate,
                            entry_mm: distance_mm,
                        });
                    }
                }
            }
            let mut reached = Vec::new();
            let mut waiting = None;
            // 没有预览说明这辆车这一拍够不到门，也越不过排队区入口。
            let Some(preview_next) = preview_next else {
                note_reserve(&mut cells, 0)?;
                return Some((cells, reached, waiting));
            };
            let first_gate = compiled
                .gate_hops
                .partition_point(|hop| *hop < first_possible);
            for gate_index in first_gate..compiled.gate_hops.len() {
                let hop = compiled.gate_hops[gate_index];
                let hop_index = usize::try_from(hop).ok()?;
                let edge = *compiled.edges.get(hop_index)?;
                let gate_progress = *lengths.get(edge.index())?;
                let at_gate = |cursor, progress| cursor == hop && progress == gate_progress;
                let reaches_gate = preview_next.route_edge_index > hop
                    || at_gate(preview_next.route_edge_index, preview_next.progress_mm)
                    || at_gate(state.route_edge_index, state.progress_mm);
                if !reaches_gate {
                    break;
                }
                let gate = compiled.hop_gate.get(hop_index).copied().flatten();
                let mut zones = Vec::new();
                let mut streams = Vec::new();
                for entry in compiled
                    .conflicts
                    .iter()
                    .filter(|entry| entry.admission_hop == hop)
                {
                    note_reserve(&mut zones, 1)?;
                    note_reserve(&mut streams, 1)?;
                    zones.push(entry.zone.index());
                    streams.push(entry.stream);
                }
                let waiting_here = compiled.waiting.iter().find(|entry| entry.entry_hop == hop);
                let waiting_member = waiting_here.is_some_and(|entry| {
                    state.waiting_membership.is_some_and(|member| {
                        member.waiting_zone == entry.zone && member.release_hop == entry.release_hop
                    })
                });
                note_reserve(&mut reached, 1)?;
                reached.push(ReachedGate {
                    hop,
                    gate,
                    zones,
                    streams,
                    has_waiting: waiting_here.is_some(),
                    waiting_member,
                    crossed_waiting: preview_next.route_edge_index > hop,
                });
            }
            let first_wait = compiled
                .waiting
                .partition_point(|entry| entry.entry_hop < first_possible);
            for occurrence in &compiled.waiting[first_wait..] {
                if state.waiting_membership.is_some_and(|member| {
                    member.waiting_zone == occurrence.zone
                        && member.release_hop == occurrence.release_hop
                }) {
                    continue;
                }
                let hop = occurrence.entry_hop;
                let hop_index = usize::try_from(hop).ok()?;
                if preview_next.route_edge_index <= hop {
                    break;
                }
                let stop_index = hop_index.checked_add(1)?;
                let distance = distance_to_occurrence_start(
                    &compiled.occurrence_segments,
                    &compiled.occurrence_offsets,
                    &compiled.segment_totals,
                    usize::try_from(state.route_edge_index).ok()?,
                    state.progress_mm,
                    stop_index,
                )?;
                let BoundedDistance::Finite(approach_mm) = distance else {
                    return None;
                };
                waiting = Some((occurrence.zone.index(), occurrence.entry_hop, approach_mm));
                break;
            }
            // 空结果仍经过同一可失败预留入口，保留故障注入与拒绝分类。
            note_reserve(&mut cells, 0)?;
            Some((cells, reached, waiting))
        })()?;
        let mut ranks = Vec::new();
        {
            let read = self.read_view();
            for gate in &reached {
                let Some(ordinal) = gate.gate else {
                    continue;
                };
                if gate.waiting_member {
                    continue;
                }
                if gate.has_waiting && !gate.crossed_waiting {
                    break;
                }
                match read.gate_policy_decision(ordinal, state.profile) {
                    GatePolicyDecision::DenyAndStop => break,
                    GatePolicyDecision::Candidate(kind) => {
                        if gate.zones.is_empty() {
                            if gate.has_waiting {
                                break;
                            }
                            continue;
                        }
                        if gate.streams.is_empty() {
                            return None;
                        }
                        let protected = kind == GateCandidateKind::Protected;
                        let policy = read.policy();
                        let mut priority = None;
                        for stream in &gate.streams {
                            let rule = policy?.stream(*stream, state.class)?;
                            priority = Some(priority.map_or(rule.priority(), |current: i32| {
                                current.min(rule.priority())
                            }));
                        }
                        let compiled = self.compiled_route(state.route)?;
                        let occurrence_index = compiled
                            .conflicts
                            .partition_point(|entry| entry.admission_hop < gate.hop)
                            as u32;
                        let (first_eligible, waiting_sequence) =
                            self.admission_clocks(state, gate.hop, occurrence_index);
                        let rank = ContenderRank::new(
                            protected,
                            priority,
                            first_eligible,
                            waiting_sequence,
                            update_sequence,
                        );
                        note_reserve(&mut ranks, gate.zones.len())?;
                        for zone in &gate.zones {
                            ranks.push((*zone, rank, gate.hop));
                        }
                        break;
                    }
                }
            }
        }
        let waiting = waiting.map(|(zone, hop, approach_mm)| {
            (
                zone,
                hop,
                WaitingEntrant {
                    vehicle: state.handle,
                    approach_mm,
                    update_sequence,
                    length_mm: state.length_mm,
                    min_gap_mm,
                },
            )
        });
        Some(ContenderNotes {
            cells,
            ranks,
            waiting,
        })
    }

    /// 格点来车与逐车记录都以这辆车的 live 序号为平局键，读取时按任何顺序归约
    /// 都留下同样两名车（`traffic-runtime-contender-frontier.md` 4.3 节）。
    fn apply_contender_notes(
        &mut self,
        handle: VehicleHandle,
        update_sequence: u32,
        notes: ContenderNotes,
    ) -> Result<(), FreshAdmissionFailure> {
        let mut contributed_cells = Vec::new();
        let mut contributed_zones = Vec::new();
        for note in notes.cells {
            let index = self.read_view().conflict_read().cell_index_of(note.address);
            let Some(index) = index else {
                return Err(FreshAdmissionFailure::StopConstraint);
            };
            contender_reserve(&mut contributed_cells, 1, AdmissionReserve::Cell)?;
            let sources = &mut self.derived.spawn_contenders.cell_sources;
            contender_reserve(&mut sources.nodes, 1, AdmissionReserve::Cell)?;
            let fresh = !sources.occupied(index);
            if !sources.push(index, handle, update_sequence, note.entry_mm, note.estimate) {
                return Err(FreshAdmissionFailure::StopConstraint);
            }
            contributed_cells.push(index);
            if fresh {
                self.derived
                    .spawn_contenders
                    .note_touched(TouchedTable::Cell, index);
            }
        }
        for (zone, rank, hop) in notes.ranks {
            contender_reserve(&mut contributed_zones, 1, AdmissionReserve::Best)?;
            contributed_zones.push(zone);
            let Some(list) = self.derived.spawn_contenders.best.get_mut(zone) else {
                return Err(FreshAdmissionFailure::StopConstraint);
            };
            contender_reserve(list, 1, AdmissionReserve::Best)?;
            let fresh = list.is_empty();
            let position = list.partition_point(|item| item.rank.sorts_before(rank));
            list.insert(
                position,
                ZoneContender {
                    rank,
                    vehicle: handle,
                    hop,
                },
            );
            if fresh {
                self.derived
                    .spawn_contenders
                    .note_touched(TouchedTable::Zone, zone);
            }
        }
        let waiting_zone = if let Some((zone, _hop, mut entrant)) = notes.waiting {
            let Some(list) = self.derived.spawn_contenders.waiting_entrants.get_mut(zone) else {
                return Err(FreshAdmissionFailure::StopConstraint);
            };
            contender_reserve(list, 1, AdmissionReserve::Waiting)?;
            let position = list.partition_point(|item| {
                (item.approach_mm, item.update_sequence)
                    < (entrant.approach_mm, entrant.update_sequence)
            });
            entrant.vehicle = handle;
            let fresh = list.is_empty();
            list.insert(position, entrant);
            if fresh {
                self.derived
                    .spawn_contenders
                    .note_touched(TouchedTable::Waiting, zone);
            }
            Some(zone)
        } else {
            None
        };
        self.store_owner(
            handle,
            OwnerContribution {
                update_sequence,
                zones: contributed_zones,
                cells: contributed_cells,
                waiting_zone,
            },
        )?;
        Ok(())
    }

    fn store_owner(
        &mut self,
        handle: VehicleHandle,
        contribution: OwnerContribution,
    ) -> Result<(), FreshAdmissionFailure> {
        let slot = handle.index() as usize;
        let owners = &mut self.derived.spawn_contenders.owners;
        if slot >= owners.len() {
            let extra = slot.saturating_add(1).saturating_sub(owners.len());
            contender_reserve(owners, extra, AdmissionReserve::Best)?;
            owners.resize_with(slot.saturating_add(1), || None);
        }
        let ranked = !contribution.zones.is_empty();
        owners[slot] = Some(contribution);
        if ranked {
            self.link_route_contender(handle);
        }
        Ok(())
    }

    /// 名单重建时清空「路线 → 申请者」链表表头。预留失败时这份名单不用索引。
    fn reset_route_contenders(&mut self) {
        let routes = self.committed.routes.len();
        let denied = admission_reserve_denied(AdmissionReserve::RecheckScratch);
        let Some(index) = self.derived.spawn_contenders.ensure_recheck_index() else {
            return;
        };
        index.linked = false;
        index.linked_count = 0;
        index.route_heads.clear();
        if denied || index.route_heads.try_reserve(routes).is_err() {
            return;
        }
        index.route_heads.resize(routes, NO_LINK);
        index.linked = true;
    }

    /// 把刚写入、冲突区列表非空的贡献记录链到它所在路线的表头。
    fn link_route_contender(&mut self, handle: VehicleHandle) {
        let route = self
            .vehicle_state(handle)
            .map(|state| state.route.index() as usize);
        let Some(index) = self.derived.spawn_contenders.recheck_index_mut() else {
            return;
        };
        if !index.linked {
            return;
        }
        let (Some(route), Ok(route_u32)) = (route, u32::try_from(route.unwrap_or(usize::MAX)))
        else {
            index.linked = false;
            return;
        };
        let slot = handle.index() as usize;
        if index.links.len() <= slot {
            let extra = slot + 1 - index.links.len();
            if index.links.try_reserve(extra).is_err() {
                index.linked = false;
                return;
            }
            index.links.resize(slot + 1, RouteContenderLink::EMPTY);
        }
        if index.route_heads.len() <= route {
            let extra = route + 1 - index.route_heads.len();
            if index.route_heads.try_reserve(extra).is_err() {
                index.linked = false;
                return;
            }
            index.route_heads.resize(route + 1, NO_LINK);
        }
        let next = index.route_heads[route];
        index.links[slot] = RouteContenderLink {
            vehicle: handle,
            route: route_u32,
            prev: NO_LINK,
            next,
        };
        if let Some(next) = index.links.get_mut(next as usize) {
            next.prev = handle.index();
        }
        index.route_heads[route] = handle.index();
        index.linked_count = index.linked_count.saturating_add(1);
    }

    /// 撤销冲突区列表非空的贡献记录时，把这辆车从路线链表里摘掉。
    fn unlink_route_contender(&mut self, handle: VehicleHandle) {
        let Some(index) = self.derived.spawn_contenders.recheck_index_mut() else {
            return;
        };
        if !index.linked {
            return;
        }
        let Some(link) = index.links.get(handle.index() as usize).copied() else {
            index.linked = false;
            return;
        };
        if link.vehicle != handle {
            index.linked = false;
            return;
        }
        if link.prev == NO_LINK {
            match index.route_heads.get_mut(link.route as usize) {
                Some(head) => *head = link.next,
                None => {
                    index.linked = false;
                    return;
                }
            }
        } else if let Some(prev) = index.links.get_mut(link.prev as usize) {
            prev.next = link.next;
        }
        if let Some(next) = index.links.get_mut(link.next as usize) {
            next.prev = link.prev;
        }
        index.linked_count = index.linked_count.saturating_sub(1);
    }

    fn edge_routes_signature(&self) -> (super::world::WorldGeneration, u32, usize) {
        (
            self.binding.world_generation,
            self.committed.live_route_count,
            self.committed.routes.len(),
        )
    }

    /// 复核能否查「边 → 路线」：已与路线注册表一致，或失效后的逐区扫描量已抵得上一次
    /// 重建（路线经过边的总次数）而重建成功。否则这次逐区扫描。
    fn edge_routes_ready(&mut self) -> bool {
        let signature = self.edge_routes_signature();
        let occurrences = self.committed.live_route_edge_occurrence_count;
        let Some(index) = self.derived.spawn_contenders.recheck_index() else {
            return false;
        };
        if index.edges_built_for == Some(signature) {
            return true;
        }
        index.scan_debt >= occurrences && self.ensure_edge_routes()
    }

    /// 「边 → 路线」压缩稀疏行与当前路线注册表一致；不一致就按计数排序重建。
    /// 预留失败或总次数超出 `u32` 下标时返回 `false`，复核退回逐区扫描。
    pub(crate) fn ensure_edge_routes(&mut self) -> bool {
        let signature = self.edge_routes_signature();
        let limit = edge_route_limit();
        let edge_count = self
            .binding
            .revision
            .traffic()
            .lane_lengths_millimetres()
            .len();
        let routes = &self.committed.routes;
        let Some(index) = self.derived.spawn_contenders.ensure_recheck_index() else {
            return false;
        };
        if index.edges_built_for == Some(signature) {
            return true;
        }
        index.edges_built_for = None;
        // 无论成败，下一次尝试都要再攒够一次重建的扫描量。
        index.scan_debt = 0;
        #[cfg(any(test, feature = "placement-fixtures"))]
        EDGE_ROUTE_REBUILDS.with(|cell| cell.set(cell.get().saturating_add(1)));
        let offsets = &mut index.edge_offsets;
        offsets.clear();
        if offsets.try_reserve(edge_count + 1).is_err() {
            return false;
        }
        offsets.resize(edge_count + 1, 0);
        // 计数：每条路线在每条经过的边上计一次（环路重复出现时重复计，查询时去重）。
        let mut total = 0usize;
        for slot in routes {
            let Some(compiled) = slot.compiled.as_ref() else {
                continue;
            };
            for edge in &compiled.edges {
                let Some(count) = offsets.get_mut(edge.index()) else {
                    return false;
                };
                if total as u64 >= limit {
                    return false;
                }
                *count += 1;
                total += 1;
            }
        }
        // 计数转为起点（独占前缀和），再按起点放置并推进，最后右移一位得到区间边界。
        let mut start = 0u32;
        for count in offsets.iter_mut().take(edge_count) {
            let here = *count;
            *count = start;
            start += here;
        }
        let edge_routes = &mut index.edge_routes;
        edge_routes.clear();
        if edge_routes.try_reserve(total).is_err() {
            return false;
        }
        edge_routes.resize(total, 0);
        for (route, slot) in routes.iter().enumerate() {
            let Some(compiled) = slot.compiled.as_ref() else {
                continue;
            };
            let Ok(route) = u32::try_from(route) else {
                return false;
            };
            for edge in &compiled.edges {
                let cursor = &mut offsets[edge.index()];
                edge_routes[*cursor as usize] = route;
                *cursor += 1;
            }
        }
        offsets.copy_within(0..edge_count, 1);
        offsets[0] = 0;
        index.edges_built_for = Some(signature);
        true
    }

    /// 「冲突区 → 路线」可用：已与路线注册表一致，或物化全部代替按冲突区物化时求值
    /// 的车数已抵得上一次重建（已注册路线数，每条路线的冲突出现与一次求值走过的
    /// 冲突出现相当）而重建成功。
    fn zone_routes_ready(&mut self) -> bool {
        let signature = self.edge_routes_signature();
        let routes = u64::from(self.committed.live_route_count);
        let Some(deferred) = self.derived.spawn_contenders.deferred() else {
            return false;
        };
        if deferred.zones_built_for == Some(signature) {
            return true;
        }
        deferred.zone_debt >= routes && self.ensure_zone_routes()
    }

    /// 按已注册路线的冲突出现计数排序重建「冲突区 → 路线」。预留失败或总次数超出
    /// `u32` 下标时返回 `false`。
    pub(crate) fn ensure_zone_routes(&mut self) -> bool {
        let signature = self.edge_routes_signature();
        let limit = edge_route_limit();
        let zone_count = self.derived.spawn_contenders.best.len();
        let routes = &self.committed.routes;
        let Some(deferred) = self.derived.spawn_contenders.ensure_scratch_deferred() else {
            return false;
        };
        if deferred.zones_built_for == Some(signature) {
            return true;
        }
        deferred.zones_built_for = None;
        deferred.zone_debt = 0;
        #[cfg(any(test, feature = "placement-fixtures"))]
        ZONE_ROUTE_REBUILDS.with(|cell| cell.set(cell.get().saturating_add(1)));
        let offsets = &mut deferred.zone_offsets;
        offsets.clear();
        if offsets.try_reserve(zone_count + 1).is_err() {
            return false;
        }
        offsets.resize(zone_count + 1, 0);
        let mut total = 0usize;
        for slot in routes {
            let Some(compiled) = slot.compiled.as_ref() else {
                continue;
            };
            for entry in &compiled.conflicts {
                let zone = entry.zone;
                let Some(count) = offsets.get_mut(zone.index()) else {
                    return false;
                };
                if total as u64 >= limit {
                    return false;
                }
                *count += 1;
                total += 1;
            }
        }
        let mut start = 0u32;
        for count in offsets.iter_mut().take(zone_count) {
            let here = *count;
            *count = start;
            start += here;
        }
        let zone_routes = &mut deferred.zone_routes;
        zone_routes.clear();
        if zone_routes.try_reserve(total).is_err() {
            return false;
        }
        zone_routes.resize(total, 0);
        for (route, slot) in routes.iter().enumerate() {
            let Some(compiled) = slot.compiled.as_ref() else {
                continue;
            };
            let Ok(route) = u32::try_from(route) else {
                return false;
            };
            for entry in &compiled.conflicts {
                let zone = entry.zone;
                let cursor = &mut offsets[zone.index()];
                zone_routes[*cursor as usize] = route;
                *cursor += 1;
            }
        }
        offsets.copy_within(0..zone_count, 1);
        offsets[0] = 0;
        deferred.zones_built_for = Some(signature);
        true
    }

    /// 某辆申请者在全冲突区扫描里第一次出现的位置：(冲突区编号, 名单内位置)。
    fn first_contender_position(&self, handle: VehicleHandle) -> Option<(usize, usize)> {
        let owner = self
            .derived
            .spawn_contenders
            .owners
            .get(handle.index() as usize)?
            .as_ref()?;
        owner
            .zones
            .iter()
            .filter_map(|zone| {
                let list = self.derived.spawn_contenders.best.get(*zone)?;
                let position = list.iter().position(|item| item.vehicle == handle)?;
                Some((*zone, position))
            })
            .min()
    }

    /// 路线经过车身所在边的申请者，按全冲突区扫描里第一次出现的顺序排列。
    fn body_contenders_by_index(
        &self,
        body: &[crate::DownstreamInterval],
    ) -> Result<Vec<VehicleHandle>, FreshAdmissionFailure> {
        let Some(index) = self.derived.spawn_contenders.recheck_index() else {
            return Err(FreshAdmissionFailure::StopConstraint);
        };
        let mut found: Vec<(usize, usize, VehicleHandle)> = Vec::new();
        for interval in body {
            let edge = interval.edge().index();
            let (Some(start), Some(end)) = (
                index.edge_offsets.get(edge).copied(),
                index.edge_offsets.get(edge + 1).copied(),
            ) else {
                continue;
            };
            let Some(routes) = index.edge_routes.get(start as usize..end as usize) else {
                return Err(FreshAdmissionFailure::StopConstraint);
            };
            for route in routes {
                let mut cursor = index
                    .route_heads
                    .get(*route as usize)
                    .copied()
                    .unwrap_or(NO_LINK);
                while cursor != NO_LINK {
                    let Some(link) = index.links.get(cursor as usize).copied() else {
                        return Err(FreshAdmissionFailure::StopConstraint);
                    };
                    cursor = link.next;
                    if found.iter().any(|(_, _, vehicle)| *vehicle == link.vehicle)
                        || self.vehicle_state(link.vehicle).is_none()
                    {
                        continue;
                    }
                    let Some((zone, position)) = self.first_contender_position(link.vehicle) else {
                        return Err(FreshAdmissionFailure::StopConstraint);
                    };
                    push_fallible(&mut found, (zone, position, link.vehicle))?;
                }
            }
        }
        found.sort_unstable_by_key(|(zone, position, _)| (*zone, *position));
        let mut vehicles = Vec::new();
        vehicles
            .try_reserve(found.len())
            .map_err(|_| FreshAdmissionFailure::OccupancyAlloc)?;
        vehicles.extend(found.into_iter().map(|(_, _, vehicle)| vehicle));
        Ok(vehicles)
    }

    /// 逐个冲突区扫描申请者名单，找出路线经过车身所在边的车，按第一次出现排列。
    /// 每辆车只判定一次；去重位图预留失败时逐条判定，结果相同。另返回检查过的名单
    /// 条目数。
    fn body_contenders_by_scan(
        &self,
        body: &[crate::DownstreamInterval],
        count_checks: bool,
    ) -> Result<(Vec<VehicleHandle>, u64), FreshAdmissionFailure> {
        let mut touching = Vec::new();
        let mut visited = 0u64;
        let words = self.derived.spawn_contenders.owners.len().div_ceil(64);
        let mut evaluated: Vec<u64> = Vec::new();
        if !admission_reserve_denied(AdmissionReserve::RecheckScratch)
            && evaluated.try_reserve_exact(words).is_ok()
        {
            evaluated.resize(words, 0);
        }
        for list in &self.derived.spawn_contenders.best {
            for contender in list {
                visited = visited.saturating_add(1);
                let vehicle = contender.vehicle;
                let slot = vehicle.index() as usize;
                let bit = 1u64 << (slot % 64);
                if evaluated
                    .get(slot / 64)
                    .is_some_and(|word| *word & bit != 0)
                {
                    continue;
                }
                if self.vehicle_state(vehicle).is_none() {
                    continue;
                }
                if let Some(word) = evaluated.get_mut(slot / 64) {
                    *word |= bit;
                }
                #[cfg(any(test, feature = "placement-fixtures"))]
                if count_checks {
                    RECHECK_BODY_CHECKS.with(|cell| cell.set(cell.get().saturating_add(1)));
                }
                #[cfg(not(any(test, feature = "placement-fixtures")))]
                let _ = count_checks;
                if self.route_touches_body(vehicle, body) {
                    push_recheck(&mut touching, vehicle)?;
                }
            }
        }
        Ok((touching, visited))
    }

    fn owner_zones(&self, handle: VehicleHandle) -> Result<Vec<usize>, FreshAdmissionFailure> {
        let Some(mark) = self
            .derived
            .spawn_contenders
            .owners
            .get(handle.index() as usize)
            .and_then(Option::as_ref)
        else {
            return Ok(Vec::new());
        };
        let mut zones = Vec::new();
        contender_reserve(&mut zones, mark.zones.len(), AdmissionReserve::Refresh)?;
        zones.extend_from_slice(&mark.zones);
        Ok(zones)
    }

    fn owner_sequence(&self, handle: VehicleHandle) -> Option<u32> {
        self.derived
            .spawn_contenders
            .owners
            .get(handle.index() as usize)
            .and_then(Option::as_ref)
            .map(|mark| mark.update_sequence)
    }

    fn revoke_owner(
        &mut self,
        handle: VehicleHandle,
        dirty: &mut Vec<usize>,
    ) -> Result<(), FreshAdmissionFailure> {
        let slot = handle.index() as usize;
        let Some(mark) = self
            .derived
            .spawn_contenders
            .owners
            .get_mut(slot)
            .and_then(Option::take)
        else {
            return Ok(());
        };
        if !mark.zones.is_empty() {
            self.unlink_route_contender(handle);
        }
        for zone in &mark.zones {
            if let Some(list) = self.derived.spawn_contenders.best.get_mut(*zone) {
                list.retain(|item| item.vehicle != handle);
            }
        }
        if let Some(zone) = mark.waiting_zone
            && let Some(list) = self.derived.spawn_contenders.waiting_entrants.get_mut(zone)
        {
            list.retain(|item| item.vehicle != handle);
        }
        for index in &mark.cells {
            self.derived
                .spawn_contenders
                .cell_sources
                .remove(*index, handle);
            remember_dirty(dirty, *index)?;
        }
        Ok(())
    }

    fn note_owner_cells(
        &self,
        handle: VehicleHandle,
        dirty: &mut Vec<usize>,
    ) -> Result<(), FreshAdmissionFailure> {
        let Some(mark) = self
            .derived
            .spawn_contenders
            .owners
            .get(handle.index() as usize)
            .and_then(Option::as_ref)
        else {
            return Ok(());
        };
        for index in &mark.cells {
            remember_dirty(dirty, *index)?;
        }
        Ok(())
    }

    fn remember_handle(
        affected: &mut Vec<VehicleHandle>,
        handle: VehicleHandle,
    ) -> Result<(), FreshAdmissionFailure> {
        if !affected.contains(&handle) {
            contender_reserve(affected, 1, AdmissionReserve::Refresh)?;
            affected.push(handle);
        }
        Ok(())
    }

    fn members_in_zones(
        &self,
        zones: &[usize],
        into: &mut Vec<VehicleHandle>,
        skip: VehicleHandle,
    ) -> Result<(), FreshAdmissionFailure> {
        for zone in zones {
            if let Some(list) = self.derived.spawn_contenders.best.get(*zone) {
                for contender in list {
                    if contender.vehicle != skip {
                        Self::remember_handle(into, contender.vehicle)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// 只刷新这次插入碰得到的旧车。每辆车只重算一次。预留失败时调用方整份作废。
    fn refresh_contender_cache(
        &mut self,
        handle: VehicleHandle,
        update_sequence: u32,
    ) -> Result<(), FreshAdmissionFailure> {
        #[cfg(any(test, feature = "placement-fixtures"))]
        INCREMENTAL_VISITS.with(|cell| cell.set(0));
        let notes = self.preview_notes(handle, update_sequence)?;
        let mut affected = Vec::new();
        let followers = self.follower_handles(handle)?;
        for follower in followers {
            if follower != handle {
                Self::remember_handle(&mut affected, follower)?;
            }
        }
        let mut zones = Vec::new();
        contender_reserve(&mut zones, notes.ranks.len(), AdmissionReserve::Refresh)?;
        zones.extend(notes.ranks.iter().map(|(zone, _, _)| *zone));
        self.members_in_zones(&zones, &mut affected, handle)?;
        if let Some((zone, _, _)) = notes.waiting
            && let Some(list) = self.derived.spawn_contenders.waiting_entrants.get(zone)
        {
            for entrant in list {
                if entrant.vehicle != handle {
                    Self::remember_handle(&mut affected, entrant.vehicle)?;
                }
            }
        }
        let mut dirty = Vec::new();
        let mut cursor = 0usize;
        while cursor < affected.len() {
            let current = affected[cursor];
            cursor = cursor.saturating_add(1);
            let Some(sequence) = self.owner_sequence(current) else {
                continue;
            };
            #[cfg(any(test, feature = "placement-fixtures"))]
            INCREMENTAL_VISITS.with(|cell| cell.set(cell.get().saturating_add(1)));
            let before = self.owner_zones(current)?;
            self.revoke_owner(current, &mut dirty)?;
            self.add_spawn_contender(current, sequence, true)?;
            self.note_owner_cells(current, &mut dirty)?;
            let after = self.owner_zones(current)?;
            if before != after {
                self.members_in_zones(&before, &mut affected, handle)?;
                self.members_in_zones(&after, &mut affected, handle)?;
            }
        }
        self.add_spawn_contender(handle, update_sequence, true)?;
        self.note_owner_cells(handle, &mut dirty)?;
        if self.derived.spawn_contenders.lazy_cells {
            // 新车已经写了全部贡献，按需读格点时不能再从 frontier 并入它的旧槽位。
            let mask = &mut self.derived.spawn_contenders.reach_mask;
            let slot = handle.index() as usize;
            let words = slot / 64 + 1;
            if mask.len() < words {
                contender_reserve(mask, words - mask.len(), AdmissionReserve::Refresh)?;
                mask.resize(words, 0);
            }
            mask[slot / 64] |= 1u64 << (slot % 64);
        }
        // 新车后面没有车时，没有前车链经过它。占用索引没跟上时无从判断，按有处理。
        let chains_changed = self.some_vehicle_waits()
            && (!self.occupancy_current()
                || match self.vehicle_state(handle) {
                    Some(state) => !self.direct_followers(&state, None)?.is_empty(),
                    None => false,
                });
        if let Some(lazy) = self.derived.spawn_contenders.lazy_mut() {
            if chains_changed {
                lazy.forget_all();
            } else {
                for index in dirty {
                    lazy.forget(index);
                }
            }
        }
        Ok(())
    }

    fn follower_handles(
        &mut self,
        handle: VehicleHandle,
    ) -> Result<Vec<VehicleHandle>, FreshAdmissionFailure> {
        let Some(state) = self.vehicle_state(handle) else {
            return Ok(Vec::new());
        };
        let input = VehicleSpawnInput::new(
            state.profile,
            state.route,
            state.route_edge_index,
            state.progress_mm,
            state.speed_mm_s,
        )
        .with_open_entrance();
        self.upstream_follower_candidates(input, state.length_mm)
    }

    fn preview_notes(
        &self,
        handle: VehicleHandle,
        update_sequence: u32,
    ) -> Result<ContenderNotes, FreshAdmissionFailure> {
        let Some(state) = self.vehicle_state(handle) else {
            return Ok(ContenderNotes {
                cells: Vec::new(),
                ranks: Vec::new(),
                waiting: None,
            });
        };
        if state.status != VehicleStatus::Active || !self.route_needs_contender(state.route) {
            return Ok(ContenderNotes {
                cells: Vec::new(),
                ranks: Vec::new(),
                waiting: None,
            });
        }
        let Some(profile) = self
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(state.profile)
        else {
            return Err(FreshAdmissionFailure::StopConstraint);
        };
        let delta_s = self.binding.config.fixed_delta_time_ms() as f32 / 1_000.0;
        let Some(preview) = self
            .read_view()
            .preview_active_vehicle_with_waiting_stop(state, delta_s, None, None)
        else {
            return Err(FreshAdmissionFailure::StopConstraint);
        };
        let notes = self.contender_notes(
            &state,
            update_sequence,
            Some(preview.next.apply(state)),
            profile.max_accel(),
            profile.emergency_decel(),
            profile.min_gap_mm(),
        );
        if take_note_alloc() {
            return Err(FreshAdmissionFailure::OccupancyAlloc);
        }
        notes.ok_or(FreshAdmissionFailure::StopConstraint)
    }

    fn restrictive_stop_mm(
        &self,
        route: crate::RouteHandle,
        route_edge_index: u32,
        progress_mm: u32,
        profile: VehicleProfileOrdinal,
    ) -> Option<u32> {
        let compiled = self.compiled_route(route)?;
        let read = self.read_view();
        let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
        let rolled = progress_mm == 0 && route_edge_index > 0;
        let mut hop = usize::try_from(if rolled {
            route_edge_index - 1
        } else {
            route_edge_index
        })
        .ok()?;
        let progress_base = if rolled {
            let edge = *compiled.edges.get(hop)?;
            *lengths.get(edge.index())?
        } else {
            progress_mm
        };
        let edge = *compiled.edges.get(hop)?;
        let mut room = lengths.get(edge.index())?.saturating_sub(progress_base);
        loop {
            if let Some(gate) = compiled.hop_gate.get(hop).copied().flatten()
                && read.gate_is_restrictive(gate, profile)
            {
                return Some(room);
            }
            hop = hop.checked_add(1)?;
            let edge = compiled.edges.get(hop).copied()?;
            room = room.saturating_add(*lengths.get(edge.index())?);
        }
    }

    fn downstream_speed_infeasible(
        &self,
        route: crate::RouteHandle,
        cursor: usize,
        progress_mm: u32,
        speed_mm_s: u32,
        emergency_decel_m_s2: f32,
    ) -> bool {
        let Some(compiled) = self.compiled_route(route) else {
            return false;
        };
        let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
        let Some(current) = compiled.edges.get(cursor).copied() else {
            return false;
        };
        let Some(current_length) = lengths.get(current.index()).copied() else {
            return false;
        };
        // 降速点按路线顺序写出。从当前位置向前累加一次，不再为每个点从头重走。
        let mut room = current_length.saturating_sub(progress_mm);
        let mut walked = cursor;
        for drop in &compiled.speed_limit_drop {
            let Ok(from) = usize::try_from(drop.from_route_edge_index) else {
                continue;
            };
            if from < cursor || speed_mm_s <= drop.target_mm_s {
                continue;
            }
            let room_mm = if from < walked {
                let Some(restarted) =
                    room_to_edge_end(compiled, lengths, cursor, progress_mm, from)
                else {
                    continue;
                };
                restarted
            } else {
                while walked < from {
                    walked = walked.saturating_add(1);
                    let Some(edge) = compiled.edges.get(walked).copied() else {
                        return false;
                    };
                    let Some(length) = lengths.get(edge.index()).copied() else {
                        return false;
                    };
                    room = room.saturating_add(length);
                }
                room
            };
            if !can_slow_to_before(speed_mm_s, drop.target_mm_s, emergency_decel_m_s2, room_mm) {
                return true;
            }
        }
        false
    }

    /// 没有前车时也预览新车自己的第一拍。红灯、未放行的边末、路的尽头，
    /// 以及已经被其他车占用的冲突区，都在这次预览里。
    fn admit_own_motion(&mut self, admission: &Admission) -> Result<(), FreshAdmissionFailure> {
        let state = admission.state;
        let notes = self
            .candidate_notes(admission)?
            .ok_or(FreshAdmissionFailure::StopConstraint)?;
        let motion = motion_or_stop(self.read_complete(|world| {
            admission.view(world).placement_motion(
                state,
                None,
                false,
                admission.update_sequence,
                None,
                &notes.cells,
            )
        })?)?;
        if projection_exceeds_emergency(
            state.speed_mm_s,
            motion,
            admission.profile.emergency_decel(),
            admission.delta_s,
        ) {
            return Err(FreshAdmissionFailure::StopConstraint);
        }
        // 第一拍没有截断，也可能已经来不及停在被拒的入口前。
        if let Some(BoundedDistance::Finite(distance_mm)) = motion.refused_entry
            && !can_stop_before(
                state.speed_mm_s,
                admission.profile.emergency_decel(),
                distance_mm,
            )
        {
            return Err(FreshAdmissionFailure::StopConstraint);
        }
        reject_existing_hard_stop(self, admission, &notes)
    }

    /// 新车加入后的申请材料。它自己是否被等候车辆挡住，也按加入之后的前车链判断。
    /// 材料不齐时返回 `None`。
    fn candidate_notes(
        &self,
        admission: &Admission,
    ) -> Result<Option<ContenderNotes>, FreshAdmissionFailure> {
        let state = &admission.state;
        let Some(preview) = self.read_view().preview_active_vehicle_with_waiting_stop(
            *state,
            admission.delta_s,
            None,
            None,
        ) else {
            return Ok(None);
        };
        let max_accel = admission.profile.max_accel();
        let notes = self.contender_notes(
            state,
            admission.update_sequence,
            Some(preview.next.apply(*state)),
            max_accel,
            admission.profile.emergency_decel(),
            admission.profile.min_gap_mm(),
        );
        if take_note_alloc() {
            return Err(FreshAdmissionFailure::OccupancyAlloc);
        }
        Ok(notes.map(|mut notes| {
            if let (Some(horizon_ms), false) = (
                self.binding.policy_binding.horizon(),
                notes.cells.is_empty(),
            ) {
                let read = StepReadView {
                    new_vehicle: Some(admission.vehicle()),
                    ..self.read_view()
                };
                let held_from_mm = held_entry_mm(read, state.into(), max_accel, horizon_ms);
                notes.cells.retain(|note| note.entry_mm < held_from_mm);
            }
            notes
        }))
    }

    /// 是否有车辆在某道 Gate 前等候。没有时不必看任何前车链。
    fn some_vehicle_waits(&self) -> bool {
        !self.committed.conflict_eligibility.is_empty()
            && self.binding.policy_binding.horizon().is_some()
    }

    /// 新车加入前后，有没有来车由计入变为不计入，或由不计入变为计入。
    ///
    /// 从新车的直接后车起逐辆比较最远位置，相同时它后面的车不受影响，不再往后找。加入
    /// 前后都没有最远位置也算相同：最远前进距离沿车队向后不减（§6.4.1），前一辆因距离
    /// 超出查询范围而没有结论时，它后面的车也没有。
    pub(super) fn changes_approaches(
        &mut self,
        candidate: NewVehicle<'_>,
    ) -> Result<bool, FreshAdmissionFailure> {
        let Some(horizon_ms) = self.binding.policy_binding.horizon() else {
            return Ok(false);
        };
        if !self.some_vehicle_waits() {
            return Ok(false);
        }
        let limit_mm = i64::from(self.chain_reach_mm(horizon_ms));
        let mut pending = self.direct_followers(candidate.state, Some(candidate))?;
        let mut next = 0usize;
        while let Some(handle) = pending.get(next).copied() {
            next += 1;
            let Some(follower) = self.vehicle_state(handle) else {
                continue;
            };
            let before = self.read_view();
            let after = StepReadView {
                new_vehicle: Some(candidate),
                ..before
            };
            if held_approach::farthest(before, (&follower).into(), limit_mm)
                == held_approach::farthest(after, (&follower).into(), limit_mm)
            {
                continue;
            }
            let max_accel = self
                .binding
                .revision
                .traffic()
                .relations()
                .vehicle_profile(follower.profile)
                .ok_or(FreshAdmissionFailure::StopConstraint)?
                .max_accel();
            let held_from = |read| held_entry_mm(read, (&follower).into(), max_accel, horizon_ms);
            if held_from(before) != held_from(after) {
                return Ok(true);
            }
            for behind in self.direct_followers(&follower, Some(candidate))? {
                push_recheck(&mut pending, behind)?;
            }
        }
        Ok(false)
    }

    /// 一次前车链查询最远能看到哪里：任一车型在证明时窗内的可达距离，加上车尾和
    /// 最小间距可能多占的长度，并且不小于停稳判定要看的范围。
    fn chain_reach_mm(&mut self, horizon_ms: u64) -> u32 {
        if let Some(reach) = self.workspace.occupancy_scratch.chain_reach_mm(horizon_ms) {
            return reach;
        }
        let traffic = self.binding.revision.traffic();
        let speed = traffic
            .lane_speed_limits_millimetres_per_second()
            .iter()
            .copied()
            .max()
            .unwrap_or(0);
        let profiles = traffic
            .entity_counts()
            .count(laneflow_static_contract::EntityKind::VehicleProfile);
        let delta_s = self.binding.config.fixed_delta_time_ms() as f32 / 1_000.0;
        let (mut travel, mut body) = (0f64, 0u32);
        for raw in 0..profiles {
            if let Some(profile) = traffic
                .relations()
                .vehicle_profile(VehicleProfileOrdinal::from_raw(raw))
            {
                travel = travel.max(horizon_reach_mm(speed, profile.max_accel(), horizon_ms));
                let rest = held_approach::rest_window_mm(profile, delta_s)
                    .and_then(|window| u32::try_from(window).ok())
                    .unwrap_or(0);
                body = body
                    .max(profile.length_mm().saturating_add(profile.min_gap_mm()))
                    .max(rest);
            }
        }
        // 浮点转整数在超出范围时取边界值。
        let reach = (travel.ceil() as u32).saturating_add(body);
        self.workspace
            .occupancy_scratch
            .remember_chain_reach_mm(horizon_ms, reach);
        reach
    }

    /// 最近前车是 `leader` 的已有车。`leader` 自己还没提交时，同时由 `new_vehicle` 给出。
    fn direct_followers(
        &mut self,
        leader: &VehicleState,
        new_vehicle: Option<NewVehicle<'_>>,
    ) -> Result<Vec<VehicleHandle>, FreshAdmissionFailure> {
        let Some(horizon_ms) = self.binding.policy_binding.horizon() else {
            return Ok(Vec::new());
        };
        let window_mm = self.chain_reach_mm(horizon_ms);
        let body = OccupiedBody {
            route: leader.route,
            cursor: leader.route_edge_index,
            front_mm: leader.progress_mm,
            length_mm: leader.length_mm,
        };
        // 一条边上只有最靠前的一辆可能直接跟着它，更后面的先遇到这一辆。
        let mut found =
            self.search_upstream(body, window_mm, false, |occupancy, window, found| {
                if window.body_end_mm > window.rear_mm {
                    // 汇入时两车可能在共用边上交错，交错的车都看一遍。
                    collect_follower_window(
                        occupancy,
                        window.edge,
                        window.rear_mm.saturating_add(1),
                        window.body_end_mm,
                        found,
                    )?;
                }
                // 前车自己的车身也有记录，不能把它当成后车而停止向上游找。
                let last = occupancy.last_record_up_to(window.edge, window.rear_mm, leader.handle);
                let Some((vehicle, sequence)) = last else {
                    return Ok(false);
                };
                push_fallible(found, (sequence, vehicle))?;
                Ok(true)
            })?;
        for vehicle in self.vehicles_before_branches(leader, Some(window_mm))? {
            push_recheck(&mut found, vehicle)?;
        }
        let read = StepReadView {
            new_vehicle,
            ..self.read_view()
        };
        let body = read
            .body_of(leader)
            .ok_or(FreshAdmissionFailure::StopConstraint)?;
        let mut reserved = Ok(());
        read.visit_branch_vehicles(leader.handle, body, |vehicle| {
            if reserved.is_ok() {
                reserved = push_recheck(&mut found, vehicle);
            }
        });
        reserved?;
        found.retain(|handle| {
            self.vehicle_state(*handle).is_some_and(|follower| {
                follower.handle != leader.handle
                    && follower.status == VehicleStatus::Active
                    && held_approach::leads(read, leader.handle, &follower, i64::from(window_mm))
            })
        });
        Ok(found)
    }

    fn admit_nearest_leader(
        &mut self,
        input: VehicleSpawnInput,
        admission: &Admission,
    ) -> Result<(), FreshAdmissionFailure> {
        let Admission {
            state,
            profile,
            update_sequence,
            delta_s,
            ..
        } = *admission;
        let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
        let follower_edges = self.route_edges(input.route()).expect("已校验的路线仍在");
        let follower_index =
            usize::try_from(input.route_edge_index()).expect("route index fits usize");
        let Some(horizon) = leader_query_horizon(input.initial_speed_mm_s(), profile, delta_s)
        else {
            return Err(FreshAdmissionFailure::UnsafeLeader(VehicleHandle::new(
                0, 0,
            )));
        };
        let Some(contact) = self.derived.occupancy.nearest_leader(
            VehicleHandle::new(u32::MAX, 0),
            follower_edges,
            follower_index,
            input.progress_mm(),
            lengths,
            horizon,
            true,
        ) else {
            return Ok(());
        };
        if self.vehicle_state(contact.vehicle).is_none() {
            return Err(FreshAdmissionFailure::UnsafeLeader(contact.vehicle));
        }
        let notes = self
            .candidate_notes(admission)?
            .ok_or(FreshAdmissionFailure::UnsafeLeader(contact.vehicle))?;
        let leader_speed_mm_s = self
            .vehicle_state(contact.vehicle)
            .map_or(0, |leader| leader.speed_mm_s);
        let motion = match self.read_complete(|world| {
            admission.view(world).placement_motion(
                state,
                Some((contact.gap_mm, leader_speed_mm_s)),
                false,
                update_sequence,
                None,
                &notes.cells,
            )
        })? {
            Ok(motion) => motion,
            Err(PlacementMotionError::Alloc) => return Err(FreshAdmissionFailure::OccupancyAlloc),
            Err(PlacementMotionError::Unprovable) => {
                return Err(FreshAdmissionFailure::UnsafeLeader(contact.vehicle));
            }
        };
        if projection_exceeds_emergency(
            input.initial_speed_mm_s(),
            motion,
            profile.emergency_decel(),
            delta_s,
        ) {
            return Err(FreshAdmissionFailure::UnsafeLeader(contact.vehicle));
        }
        Ok(())
    }

    fn admit_direct_followers(
        &mut self,
        input: VehicleSpawnInput,
        vehicle_length_mm: u32,
        delta_s: f32,
    ) -> Result<(), FreshAdmissionFailure> {
        let candidates = self.upstream_follower_candidates(input, vehicle_length_mm)?;
        // 下面的运动比较可能先物化延后的名单（可变借用），边长从共享修订读。
        let revision = std::sync::Arc::clone(&self.binding.revision);
        let lengths = revision.traffic().lane_lengths_millimetres();
        let candidate_index =
            usize::try_from(input.route_edge_index()).expect("route index fits usize");
        #[cfg(test)]
        FOLLOWER_CANDIDATES.with(|count| {
            count.set(count.get().saturating_add(candidates.len() as u64));
        });
        for handle in candidates {
            let Some(follower) = self.vehicle_state(handle) else {
                continue;
            };
            if follower.status != VehicleStatus::Active || follower.speed_mm_s == 0 {
                continue;
            }
            let Some(follower_edges) = self.route_edges(follower.route) else {
                return Err(FreshAdmissionFailure::UnsafeFollower(handle));
            };
            let Ok(follower_index) = usize::try_from(follower.route_edge_index) else {
                return Err(FreshAdmissionFailure::UnsafeFollower(handle));
            };
            let candidate_edges = self.route_edges(input.route()).expect("已校验的路线仍在");
            let Some(candidate_gap) = occupancy_front_gap(
                lengths,
                follower_edges,
                follower_index,
                follower.progress_mm,
                candidate_edges,
                candidate_index,
                input.progress_mm(),
                vehicle_length_mm,
            ) else {
                continue;
            };
            if candidate_gap < 0 {
                continue;
            }
            let candidate_gap_limit = u32::try_from(candidate_gap).unwrap_or(u32::MAX);
            if self
                .derived
                .occupancy
                .leader_gap(
                    handle,
                    follower_edges,
                    follower_index,
                    follower.progress_mm,
                    lengths,
                    LeaderQueryHorizon::new(candidate_gap_limit, u32::MAX),
                )
                .is_some()
            {
                continue;
            }
            let profile = self
                .binding
                .revision
                .traffic()
                .relations()
                .vehicle_profile(follower.profile)
                .ok_or(FreshAdmissionFailure::UnsafeFollower(handle))?;
            let sequence = self
                .recorded_sequence(handle)
                .ok_or(FreshAdmissionFailure::UnsafeFollower(handle))?;
            let before = match self.read_complete(|world| {
                world
                    .read_view()
                    .placement_motion(follower, None, false, sequence, None, &[])
            })? {
                Ok(motion) => motion,
                Err(PlacementMotionError::Alloc) => {
                    return Err(FreshAdmissionFailure::OccupancyAlloc);
                }
                Err(PlacementMotionError::Unprovable) => {
                    return Err(FreshAdmissionFailure::UnsafeFollower(handle));
                }
            };
            let after = match self.read_complete(|world| {
                world.read_view().placement_motion(
                    follower,
                    Some((candidate_gap, input.initial_speed_mm_s())),
                    false,
                    sequence,
                    None,
                    &[],
                )
            })? {
                Ok(motion) => motion,
                Err(PlacementMotionError::Alloc) => {
                    return Err(FreshAdmissionFailure::OccupancyAlloc);
                }
                Err(PlacementMotionError::Unprovable) => {
                    return Err(FreshAdmissionFailure::UnsafeFollower(handle));
                }
            };
            let before_bad = projection_exceeds_emergency(
                follower.speed_mm_s,
                before,
                profile.emergency_decel(),
                delta_s,
            );
            let after_bad = projection_exceeds_emergency(
                follower.speed_mm_s,
                after,
                profile.emergency_decel(),
                delta_s,
            );
            if !before_bad && after_bad {
                return Err(FreshAdmissionFailure::UnsafeFollower(handle));
            }
        }
        Ok(())
    }

    /// 车身所在边，以及制动窗内能开到候选车的上游边。精确路线过滤仍在调用方。
    fn upstream_follower_candidates(
        &mut self,
        input: VehicleSpawnInput,
        vehicle_length_mm: u32,
    ) -> Result<Vec<VehicleHandle>, FreshAdmissionFailure> {
        let reach = self.max_follower_bumper_mm();
        let body = OccupiedBody {
            route: input.route(),
            cursor: input.route_edge_index(),
            front_mm: input.progress_mm(),
            length_mm: vehicle_length_mm,
        };
        self.search_upstream(body, reach, false, |occupancy, window, found| {
            collect_follower_window(
                occupancy,
                window.edge,
                window.rear_mm.saturating_sub(window.budget_mm),
                window.rear_mm,
                found,
            )?;
            Ok(false)
        })
    }

    /// 从一段车身起逐边向上游走，直到走过的距离超过 `reach`。每条边交给 `collect` 收集
    /// 车辆；它返回 `true` 时不再从这条边继续往上游走。`across_handoffs` 为真时，也走可以登记横移到
    /// 这条边的相邻边。
    pub(super) fn search_upstream(
        &mut self,
        body: OccupiedBody,
        reach: u32,
        across_handoffs: bool,
        collect: impl Fn(
            &super::occupancy::OccupancyIndex,
            FollowerWindow,
            &mut Vec<(u32, VehicleHandle)>,
        ) -> Result<bool, FreshAdmissionFailure>,
    ) -> Result<Vec<VehicleHandle>, FreshAdmissionFailure> {
        let Some(registered) = self.route_edges(body.route) else {
            return Ok(Vec::new());
        };
        let Ok(cursor) = usize::try_from(body.cursor) else {
            return Ok(Vec::new());
        };
        // 距离表借出期间不能再借用整份世界。路线边先复制出来。
        let mut edges = Vec::new();
        edges
            .try_reserve(registered.len())
            .map_err(|_| FreshAdmissionFailure::OccupancyAlloc)?;
        edges.extend_from_slice(registered);
        let traffic = self.binding.revision.traffic();
        self.workspace
            .occupancy_scratch
            .ensure_maneuver_upstream(traffic)
            .map_err(|_| FreshAdmissionFailure::OccupancyAlloc)?;
        let edge_count = usize::try_from(traffic.lane_edge_count()).unwrap_or(0);
        let generation = self
            .workspace
            .occupancy_scratch
            .begin_upstream_search(edge_count)
            .map_err(|_| FreshAdmissionFailure::OccupancyAlloc)?;
        let (upstream_seen, upstream_distance) =
            self.workspace.occupancy_scratch.take_upstream_tables();
        let mut restore_upstream = UpstreamTableRestore {
            scratch: &mut self.workspace.occupancy_scratch,
            seen: upstream_seen,
            distance: upstream_distance,
        };
        let lengths = traffic.lane_lengths_millimetres();
        let mut intervals: Vec<(laneflow_static_contract::LaneEdgeOrdinal, u32, u32)> = Vec::new();
        let mut alloc_failed = false;
        let _ = for_each_admission_interval(
            lengths,
            &edges,
            cursor,
            body.front_mm,
            body.length_mm,
            |edge, lo, hi| {
                if alloc_failed {
                    return;
                }
                // 环线上同一条物理边可以有两段车身。两段后杠都要留，不能只留更小的那个。
                if intervals.try_reserve(1).is_err() {
                    alloc_failed = true;
                } else {
                    intervals.push((edge, lo, hi));
                }
            },
        );
        if alloc_failed {
            return Err(FreshAdmissionFailure::OccupancyAlloc);
        }
        if intervals.is_empty()
            && let Some(edge) = edges.get(cursor).copied()
        {
            push_fallible(&mut intervals, (edge, body.front_mm, body.front_mm))?;
        }
        let mut found = Vec::new();
        let mut search = UpstreamSearch {
            reach,
            generation,
            handoffs: across_handoffs.then_some(&self.binding.revision),
            body_edges: Vec::new(),
            pending: BinaryHeap::new(),
        };
        // 车身跨边时先按后杠开窗。距离为 0 的再次进入仍是这次车身。
        // 绕环走过一段正距离后再回到这条物理边，按上游窗口再查一次。
        for (edge, rear_lo, front_hi) in intervals {
            push_fallible(&mut search.body_edges, edge.raw())?;
            let window = FollowerWindow {
                edge,
                rear_mm: rear_lo,
                body_end_mm: front_hi,
                budget_mm: reach,
            };
            if !collect(&self.derived.occupancy, window, &mut found)? && rear_lo <= reach {
                relax_follower_upstream(
                    traffic,
                    restore_upstream.scratch,
                    &mut restore_upstream.seen,
                    &mut restore_upstream.distance,
                    edge,
                    rear_lo,
                    &mut search,
                )?;
            }
        }
        while let Some(Reverse((behind_end, raw))) = search.pending.pop() {
            if upstream_best(
                &restore_upstream.seen,
                &restore_upstream.distance,
                search.generation,
                raw,
            ) != Some(behind_end)
                || behind_end > search.reach
            {
                continue;
            }
            let edge = laneflow_static_contract::LaneEdgeOrdinal::from_raw(raw);
            let length = lengths.get(edge.index()).copied().unwrap_or(0);
            let window = FollowerWindow {
                edge,
                rear_mm: length,
                body_end_mm: length,
                budget_mm: reach - behind_end,
            };
            let blocked = collect(&self.derived.occupancy, window, &mut found)?;
            let next = behind_end.saturating_add(length);
            if !blocked && next <= reach {
                relax_follower_upstream(
                    traffic,
                    restore_upstream.scratch,
                    &mut restore_upstream.seen,
                    &mut restore_upstream.distance,
                    edge,
                    next,
                    &mut search,
                )?;
            }
        }
        found.sort_unstable_by_key(|(sequence, handle)| (handle.index(), *sequence));
        found.dedup_by_key(|(_, handle)| handle.index());
        found.sort_unstable_by_key(|(sequence, handle)| (*sequence, handle.index()));
        let mut handles = Vec::new();
        handles
            .try_reserve(found.len())
            .map_err(|_| FreshAdmissionFailure::OccupancyAlloc)?;
        handles.extend(found.into_iter().map(|(_, handle)| handle));
        Ok(handles)
    }

    fn max_follower_bumper_mm(&mut self) -> u32 {
        if let Some(reach) = self.workspace.occupancy_scratch.follower_bumper_mm() {
            return reach;
        }
        let traffic = self.binding.revision.traffic();
        let delta_s = self.binding.config.fixed_delta_time_ms() as f32 / 1_000.0;
        let speed = traffic
            .lane_speed_limits_millimetres_per_second()
            .iter()
            .copied()
            .max()
            .unwrap_or(0);
        let profiles = traffic
            .entity_counts()
            .count(laneflow_static_contract::EntityKind::VehicleProfile);
        let mut reach = 0u32;
        for raw in 0..profiles {
            let Some(profile) = traffic
                .relations()
                .vehicle_profile(VehicleProfileOrdinal::from_raw(raw))
            else {
                continue;
            };
            if let Some(horizon) = leader_query_horizon(speed, profile, delta_s) {
                reach = reach.max(horizon.bumper_gap_mm);
            }
        }
        self.workspace
            .occupancy_scratch
            .remember_follower_bumper_mm(reach);
        reach
    }

    /// 活动顺序里的序号。先用争用名单上记下的，没有再看占用记录。
    fn recorded_sequence(&self, handle: VehicleHandle) -> Option<u32> {
        if let Some(sequence) = self.owner_sequence(handle) {
            return Some(sequence);
        }
        let state = self.vehicle_state(handle)?;
        let edges = self.route_edges(state.route)?;
        let index = usize::try_from(state.route_edge_index).ok()?;
        let edge = *edges.get(index)?;
        let mut found = None;
        self.derived.occupancy.for_each_record_in_hi_window(
            edge,
            state.progress_mm,
            state.progress_mm,
            |vehicle, sequence| {
                if vehicle == handle {
                    found = Some(sequence);
                }
            },
        );
        found
    }

    /// 车身铺开的半开区间。贴成一点的零长度不占下游。
    fn candidate_body_intervals(
        &self,
        state: &VehicleState,
    ) -> Result<Vec<crate::DownstreamInterval>, FreshAdmissionFailure> {
        let Some(compiled) = self.compiled_route(state.route) else {
            return Err(FreshAdmissionFailure::StopConstraint);
        };
        let lengths = self.binding.revision.traffic().lane_lengths_millimetres();
        let Ok(index) = usize::try_from(state.route_edge_index) else {
            return Err(FreshAdmissionFailure::StopConstraint);
        };
        let mut intervals = Vec::new();
        let slots = body_interval_slots(state.length_mm);
        super::tick::note_body_reserve(slots);
        intervals
            .try_reserve(slots)
            .map_err(|_| FreshAdmissionFailure::OccupancyAlloc)?;
        let walked = for_each_occupancy_interval(
            lengths,
            &compiled.edges,
            index,
            state.progress_mm,
            state.length_mm,
            |edge, start_mm, end_mm| {
                if let Some(interval) = crate::DownstreamInterval::new(edge, start_mm, end_mm) {
                    intervals.push(interval);
                }
            },
        );
        if walked.is_none() {
            return Err(FreshAdmissionFailure::StopConstraint);
        }
        Ok(intervals)
    }

    fn route_touches_body(
        &self,
        handle: VehicleHandle,
        body: &[crate::DownstreamInterval],
    ) -> bool {
        let Some(state) = self.vehicle_state(handle) else {
            return false;
        };
        let Some(edges) = self.route_edges(state.route) else {
            return false;
        };
        edges
            .iter()
            .any(|edge| body.iter().any(|interval| interval.edge() == *edge))
    }

    /// 这次新车可能碰到的已有车：后车、同区申请者、让行格点上的车、车身、已提交下游，以及这一拍会申到同一段下游的车。
    fn recheck_targets(
        &mut self,
        candidate: &VehicleState,
        notes: &ContenderNotes,
        claims: &[crate::DownstreamInterval],
        claim_gap_mm: u32,
    ) -> Result<Vec<(u32, VehicleHandle)>, FreshAdmissionFailure> {
        if super::tick::full_recheck_enabled() {
            let mut paired = Vec::new();
            paired
                .try_reserve(self.committed.live_order.len())
                .map_err(|_| FreshAdmissionFailure::OccupancyAlloc)?;
            for (sequence, handle) in self.committed.live_order.iter().copied().enumerate() {
                let Ok(sequence) = u32::try_from(sequence) else {
                    return Err(FreshAdmissionFailure::OccupancyAlloc);
                };
                paired.push((sequence, handle));
            }
            return Ok(paired);
        }
        let mut handles = Vec::new();
        let input = VehicleSpawnInput::new(
            candidate.profile,
            candidate.route,
            candidate.route_edge_index,
            candidate.progress_mm,
            candidate.speed_mm_s,
        )
        .with_open_entrance();
        for handle in self.upstream_follower_candidates(input, candidate.length_mm)? {
            push_recheck(&mut handles, handle)?;
        }
        let mut zones = Vec::new();
        zones
            .try_reserve(notes.ranks.len())
            .map_err(|_| FreshAdmissionFailure::OccupancyAlloc)?;
        for (zone, _, _) in &notes.ranks {
            if !zones.contains(zone) {
                zones.push(*zone);
            }
        }
        let mut zone_cursor = 0usize;
        while zone_cursor < zones.len() {
            let zone = zones[zone_cursor];
            zone_cursor = zone_cursor.saturating_add(1);
            let filled = self.materialize_zone(zone);
            self.materialized(filled)?;
            self.push_zone_contenders(zone, &mut handles)?;
        }
        if let Some((zone, _, _)) = notes.waiting {
            let filled = self.materialize_all();
            self.materialized(filled)?;
            self.push_waiting_entrants(zone, &mut handles)?;
        }
        for ApproachNote { address, .. } in &notes.cells {
            let zone_slot = address.zone().index();
            let filled = self.materialize_zone(zone_slot);
            self.materialized(filled)?;
            self.push_zone_contenders(zone_slot, &mut handles)?;
            let Some(index) = self.read_view().conflict_read().cell_index_of(*address) else {
                continue;
            };
            let slot = match self.read_view().contender_cell(index, *address) {
                Ok(Some(slot)) => slot,
                Ok(None) => continue,
                Err(()) => return Err(FreshAdmissionFailure::StopConstraint),
            };
            for owner in slot.retained_owners().into_iter().flatten() {
                push_recheck(&mut handles, owner)?;
            }
        }
        let body = self.candidate_body_intervals(candidate)?;
        if !body.is_empty() {
            // 路线经过车身所在边的车先物化，链表与逐区扫描都只需要这些路线完整。
            let filled = self.materialize_body_routes(&body);
            self.materialized(filled)?;
            let body_gap = self
                .binding
                .revision
                .traffic()
                .relations()
                .vehicle_profile(candidate.profile)
                .map(|profile| profile.min_gap_mm())
                .ok_or(FreshAdmissionFailure::StopConstraint)?;
            // 路线经过车身所在边的申请者：先查「边 → 路线 → 申请者」索引，索引不可用时
            // 逐个冲突区扫描。各路径得到同样的车和同样的先后。
            let linked = if admission_reserve_denied(AdmissionReserve::RecheckScratch) {
                None
            } else {
                self.derived
                    .spawn_contenders
                    .recheck_index()
                    .filter(|index| index.linked)
                    .map(|index| index.linked_count)
            };
            let touching = if linked == Some(0) {
                #[cfg(any(test, feature = "placement-fixtures"))]
                assert!(
                    self.body_contenders_by_scan(&body, false)?.0.is_empty(),
                    "an empty route index must match the zone scan"
                );
                Vec::new()
            } else if linked.is_some() && self.edge_routes_ready() {
                let found = self.body_contenders_by_index(&body)?;
                #[cfg(any(test, feature = "placement-fixtures"))]
                {
                    RECHECK_BODY_CHECKS.with(|cell| {
                        cell.set(cell.get().saturating_add(found.len() as u64));
                    });
                    assert_eq!(
                        found,
                        self.body_contenders_by_scan(&body, false)?.0,
                        "route index must match the zone scan"
                    );
                }
                found
            } else {
                let (found, visited) = self.body_contenders_by_scan(&body, true)?;
                if linked.is_some()
                    && let Some(index) = self.derived.spawn_contenders.recheck_index_mut()
                {
                    index.scan_debt = index.scan_debt.saturating_add(visited);
                }
                found
            };
            for vehicle in touching {
                push_recheck(&mut handles, vehicle)?;
            }
            let mut overlapped = Vec::new();
            let claim_count = self.read_view().conflict_read().committed_downstream_len();
            overlapped
                .try_reserve(claim_count)
                .map_err(|_| FreshAdmissionFailure::OccupancyAlloc)?;
            self.read_view()
                .conflict_read()
                .for_each_committed_downstream(|owner, interval, gap| {
                    if body
                        .iter()
                        .any(|occupied| intervals_conflict(*occupied, body_gap, interval, gap))
                    {
                        overlapped.push(owner);
                    }
                });
            for owner in overlapped {
                push_recheck(&mut handles, owner)?;
            }
            for interval in &body {
                let mut present = Vec::new();
                let mut allocation_failed = false;
                self.derived.occupancy.for_each_record_in_hi_window(
                    interval.edge(),
                    interval.start_mm(),
                    interval.end_mm().saturating_sub(1),
                    |vehicle, _| {
                        if present.try_reserve(1).is_err() {
                            allocation_failed = true;
                            return;
                        }
                        present.push(vehicle);
                    },
                );
                if allocation_failed {
                    return Err(FreshAdmissionFailure::OccupancyAlloc);
                }
                for vehicle in present {
                    push_recheck(&mut handles, vehicle)?;
                }
            }
        }
        let sharing = self
            .read_complete(|world| {
                world
                    .read_view()
                    .contenders_sharing_downstream(claims, claim_gap_mm)
            })?
            .map_err(|error| match error {
                super::tick::PlacementMotionError::Alloc => FreshAdmissionFailure::OccupancyAlloc,
                super::tick::PlacementMotionError::Unprovable => {
                    FreshAdmissionFailure::StopConstraint
                }
            })?;
        for handle in sharing {
            push_recheck(&mut handles, handle)?;
        }
        let mut paired = Vec::new();
        paired
            .try_reserve(handles.len())
            .map_err(|_| FreshAdmissionFailure::OccupancyAlloc)?;
        for handle in handles {
            if handle == candidate.handle {
                continue;
            }
            let Some(state) = self.vehicle_state(handle) else {
                continue;
            };
            if state.status != VehicleStatus::Active {
                continue;
            }
            let Some(sequence) = self.recorded_sequence(handle) else {
                continue;
            };
            paired.push((sequence, handle));
        }
        Ok(paired)
    }

    fn push_zone_contenders(
        &self,
        zone: usize,
        handles: &mut Vec<VehicleHandle>,
    ) -> Result<(), FreshAdmissionFailure> {
        let Some(len) = self
            .derived
            .spawn_contenders
            .best
            .get(zone)
            .map(|list| list.len())
        else {
            return Ok(());
        };
        let mut item = 0usize;
        while item < len {
            let Some(vehicle) = self
                .derived
                .spawn_contenders
                .best
                .get(zone)
                .and_then(|list| list.get(item))
                .map(|contender| contender.vehicle)
            else {
                break;
            };
            item = item.saturating_add(1);
            push_recheck(handles, vehicle)?;
        }
        Ok(())
    }

    fn push_waiting_entrants(
        &self,
        zone: usize,
        handles: &mut Vec<VehicleHandle>,
    ) -> Result<(), FreshAdmissionFailure> {
        let Some(len) = self
            .derived
            .spawn_contenders
            .waiting_entrants
            .get(zone)
            .map(|list| list.len())
        else {
            return Ok(());
        };
        let mut item = 0usize;
        while item < len {
            let Some(vehicle) = self
                .derived
                .spawn_contenders
                .waiting_entrants
                .get(zone)
                .and_then(|list| list.get(item))
                .map(|entrant| entrant.vehicle)
            else {
                break;
            };
            item = item.saturating_add(1);
            push_recheck(handles, vehicle)?;
        }
        Ok(())
    }
}

fn collect_follower_window(
    occupancy: &super::occupancy::OccupancyIndex,
    edge: laneflow_static_contract::LaneEdgeOrdinal,
    min_hi: u32,
    max_hi: u32,
    found: &mut Vec<(u32, VehicleHandle)>,
) -> Result<(), FreshAdmissionFailure> {
    let mut alloc_failed = false;
    occupancy.for_each_record_in_hi_window(edge, min_hi, max_hi, |vehicle, sequence| {
        if alloc_failed {
            return;
        }
        if found.try_reserve(1).is_err() {
            alloc_failed = true;
        } else {
            found.push((sequence, vehicle));
        }
    });
    if alloc_failed {
        Err(FreshAdmissionFailure::OccupancyAlloc)
    } else {
        Ok(())
    }
}

/// 一段车身在路线上的位置。
pub(super) struct OccupiedBody {
    pub(super) route: crate::RouteHandle,
    pub(super) cursor: u32,
    pub(super) front_mm: u32,
    pub(super) length_mm: u32,
}

/// 向上游走到的一条边上，后车车头可能在的范围。
pub(super) struct FollowerWindow {
    pub(super) edge: laneflow_static_contract::LaneEdgeOrdinal,
    /// 车身后端；车身不在这条边上时是边的末端。
    rear_mm: u32,
    /// 车身前端；车身不在这条边上时等于 `rear_mm`。
    body_end_mm: u32,
    /// 从 `rear_mm` 还可以往后找多远。
    budget_mm: u32,
}

/// 一次准入中待提交的新车。
struct Admission {
    state: VehicleState,
    profile: laneflow_static_network::VehicleProfileView,
    update_sequence: u32,
    delta_s: f32,
    /// 新车会使某些来车是否计入发生变化，要按它加入之后的前车链读取格点。
    changes_approaches: bool,
}

impl Admission {
    fn vehicle(&self) -> NewVehicle<'_> {
        NewVehicle {
            state: &self.state,
            update_sequence: self.update_sequence,
        }
    }

    /// 新车加入之后的只读视图。没有来车受影响时与已提交视图读到的格点相同。
    fn view<'a>(&'a self, world: &'a crate::kernel::state::WorldState) -> StepReadView<'a> {
        StepReadView {
            new_vehicle: self.changes_approaches.then_some(self.vehicle()),
            ..world.read_view()
        }
    }
}

struct UpstreamSearch<'a> {
    reach: u32,
    generation: u32,
    /// 为空时不走登记横移的来路。
    handoffs: Option<&'a laneflow_static_network::SharedNetworkRevision>,
    body_edges: Vec<u32>,
    pending: BinaryHeap<Reverse<(u32, u32)>>,
}

struct UpstreamTableRestore<'a> {
    scratch: &'a mut super::occupancy::OccupancyScratch,
    seen: Vec<u32>,
    distance: Vec<u32>,
}

impl Drop for UpstreamTableRestore<'_> {
    fn drop(&mut self) {
        self.scratch.restore_upstream_tables(
            std::mem::take(&mut self.seen),
            std::mem::take(&mut self.distance),
        );
    }
}

fn upstream_best(seen: &[u32], distance: &[u32], generation: u32, raw: u32) -> Option<u32> {
    let index = usize::try_from(raw).ok()?;
    (seen.get(index).copied() == Some(generation))
        .then_some(distance.get(index).copied())
        .flatten()
}

fn relax_follower_upstream(
    traffic: &laneflow_static_network::SharedTrafficNetwork,
    scratch: &super::occupancy::OccupancyScratch,
    seen: &mut [u32],
    distance: &mut [u32],
    edge: laneflow_static_contract::LaneEdgeOrdinal,
    behind_end: u32,
    search: &mut UpstreamSearch<'_>,
) -> Result<(), FreshAdmissionFailure> {
    if behind_end > search.reach {
        return Ok(());
    }
    // 横移的两侧互为来路。没有站位映射的边不能登记横移。
    let beside = search
        .handoffs
        .and_then(|revision| revision.handoff_targets(edge, None).ok());
    for target in beside.into_iter().flatten() {
        note_shorter_upstream(target.edges()[1], behind_end, search, seen, distance)?;
    }
    if let Some(predecessors) = traffic.predecessors(edge) {
        for predecessor in predecessors {
            note_shorter_upstream(*predecessor, behind_end, search, seen, distance)?;
        }
    }
    for raw in scratch.maneuver_upstream(edge) {
        note_shorter_upstream(
            laneflow_static_contract::LaneEdgeOrdinal::from_raw(*raw),
            behind_end,
            search,
            seen,
            distance,
        )?;
    }
    Ok(())
}

pub(super) fn preview_vehicle(
    input: VehicleSpawnInput,
    profile: laneflow_static_network::VehicleProfileView,
    vehicle_length_mm: u32,
) -> VehicleState {
    VehicleState {
        handle: NEW_VEHICLE,
        profile: input.profile(),
        class: profile.class(),
        route: input.route(),
        route_edge_index: input.route_edge_index(),
        progress_mm: input.progress_mm(),
        carry_um: 0,
        speed_mm_s: input.initial_speed_mm_s(),
        length_mm: vehicle_length_mm,
        status: VehicleStatus::Active,
        maneuver_traversal: None,
        waiting_membership: None,
    }
}

fn note_shorter_upstream(
    edge: laneflow_static_contract::LaneEdgeOrdinal,
    behind_end: u32,
    search: &mut UpstreamSearch<'_>,
    seen: &mut [u32],
    distance: &mut [u32],
) -> Result<(), FreshAdmissionFailure> {
    let raw = edge.raw();
    // 后杠那一次出现已经开过窗。绕环后再遇到同一条物理边时，behind_end 是走过的正距离。
    if behind_end == 0 && search.body_edges.contains(&raw) {
        return Ok(());
    }
    if !note_upstream_distance(seen, distance, search.generation, raw, behind_end) {
        return Ok(());
    }
    search
        .pending
        .try_reserve(1)
        .map_err(|_| FreshAdmissionFailure::OccupancyAlloc)?;
    search.pending.push(Reverse((behind_end, raw)));
    Ok(())
}

fn note_upstream_distance(
    seen: &mut [u32],
    distance: &mut [u32],
    generation: u32,
    raw: u32,
    behind_end: u32,
) -> bool {
    let Ok(index) = usize::try_from(raw) else {
        return false;
    };
    let (Some(seen), Some(best)) = (seen.get_mut(index), distance.get_mut(index)) else {
        return false;
    };
    if *seen == generation {
        if *best <= behind_end {
            return false;
        }
        *best = behind_end;
        return true;
    }
    *seen = generation;
    *best = behind_end;
    true
}

fn remember_dirty(dirty: &mut Vec<usize>, index: usize) -> Result<(), FreshAdmissionFailure> {
    if dirty.contains(&index) {
        return Ok(());
    }
    dirty
        .try_reserve(1)
        .map_err(|_| FreshAdmissionFailure::OccupancyAlloc)?;
    dirty.push(index);
    Ok(())
}

fn push_recheck(
    handles: &mut Vec<VehicleHandle>,
    handle: VehicleHandle,
) -> Result<(), FreshAdmissionFailure> {
    if handles.contains(&handle) {
        return Ok(());
    }
    push_fallible(handles, handle)
}

fn push_fallible<T>(items: &mut Vec<T>, value: T) -> Result<(), FreshAdmissionFailure> {
    items
        .try_reserve(1)
        .map_err(|_| FreshAdmissionFailure::OccupancyAlloc)?;
    items.push(value);
    Ok(())
}

fn motion_or_stop(
    motion: Result<PlacementMotion, PlacementMotionError>,
) -> Result<PlacementMotion, FreshAdmissionFailure> {
    match motion {
        Ok(motion) => Ok(motion),
        Err(PlacementMotionError::Alloc) => Err(FreshAdmissionFailure::OccupancyAlloc),
        Err(PlacementMotionError::Unprovable) => Err(FreshAdmissionFailure::StopConstraint),
    }
}

/// 材料不齐时不算这次新造成的急停。分配失败仍往外传。
fn proved_motion(
    motion: Result<PlacementMotion, PlacementMotionError>,
) -> Result<Option<PlacementMotion>, FreshAdmissionFailure> {
    match motion {
        Ok(motion) => Ok(Some(motion)),
        Err(PlacementMotionError::Alloc) => Err(FreshAdmissionFailure::OccupancyAlloc),
        Err(PlacementMotionError::Unprovable) => Ok(None),
    }
}

/// 新车若会让已经在路上的车这一拍超出紧急制动，拒绝这次生成。
/// 旧车本来就会急停的，不算这次造成的。没有路口申请的路线仍要看车身占住的下游。
fn reject_existing_hard_stop(
    world: &mut crate::kernel::state::WorldState,
    admission: &Admission,
    notes: &ContenderNotes,
) -> Result<(), FreshAdmissionFailure> {
    let candidate = &admission.state;
    let (candidate_blocked_at, candidate_claims, gap_mm) = if world
        .route_needs_contender(candidate.route)
    {
        match world.read_complete(|world| {
            admission.view(world).candidate_hold(
                candidate,
                admission.update_sequence,
                notes.ranks.first().map(|(_, _, hop)| *hop),
                &notes.cells,
            )
        })? {
            Ok(hold) => hold,
            Err(PlacementMotionError::Alloc) => return Err(FreshAdmissionFailure::OccupancyAlloc),
            Err(PlacementMotionError::Unprovable) => {
                return Err(FreshAdmissionFailure::StopConstraint);
            }
        }
    } else {
        (None, Vec::new(), 0)
    };
    let targets = world.recheck_targets(candidate, notes, &candidate_claims, gap_mm)?;
    for (existing_sequence, handle) in targets {
        let Some(existing) = world.vehicle_state(handle) else {
            continue;
        };
        if existing.status != VehicleStatus::Active {
            continue;
        }
        super::tick::note_recheck_visit();
        let induced = match world.read_complete(|world| {
            world.read_view().incoming_hard_stop(
                &existing,
                existing_sequence,
                super::tick::IncomingPressure {
                    approaches: &notes.cells,
                    ranks: &notes.ranks,
                    waiting: notes.waiting,
                    candidate,
                    candidate_sequence: admission.update_sequence,
                    candidate_blocked_at,
                    candidate_claims: &candidate_claims,
                    candidate_gap_mm: gap_mm,
                },
            )
        })? {
            Ok(induced) => induced,
            Err(PlacementMotionError::Alloc) => {
                return Err(FreshAdmissionFailure::OccupancyAlloc);
            }
            Err(PlacementMotionError::Unprovable) => continue,
        };
        if let Some(induced) = induced {
            reject_induced_stop(
                world,
                existing,
                existing_sequence,
                induced,
                admission.delta_s,
            )?;
        }
    }
    if !admission.changes_approaches {
        return Ok(());
    }
    // 有来车是否计入变了：它让行的车可能获准，再占住别的车要用的路口或下游。按名次
    // 把加入前后各算一遍，本来能占上、加入后占不上的车都要复核。
    let outcome = |granted: Result<Vec<_>, PlacementMotionError>| {
        granted.map_err(|_| FreshAdmissionFailure::OccupancyAlloc)
    };
    let before =
        outcome(world.read_complete(|world| world.read_view().granted_requests(&[], None))?)?;
    let mut after = outcome(world.read_complete(|world| {
        let newcomer = NewcomerRequest {
            state: candidate,
            update_sequence: admission.update_sequence,
            ranks: &notes.ranks,
            granted: notes.ranks.first().is_some_and(|(_, _, hop)| {
                candidate_blocked_at.is_none_or(|blocked| *hop < blocked)
            }),
            claims: &candidate_claims,
            gap_mm,
        };
        admission
            .view(world)
            .granted_requests(&notes.cells, Some(newcomer))
    })?)?;
    let key = |&(handle, hop): &(VehicleHandle, u32)| (handle.index(), handle.generation(), hop);
    after.sort_unstable_by_key(key);
    for (handle, hop) in before {
        if after
            .binary_search_by_key(&key(&(handle, hop)), key)
            .is_ok()
        {
            continue;
        }
        let (Some(existing), Some(existing_sequence)) =
            (world.vehicle_state(handle), world.recorded_sequence(handle))
        else {
            continue;
        };
        super::tick::note_recheck_visit();
        let distance = world.compiled_route(existing.route).and_then(|compiled| {
            distance_to_occurrence_start(
                &compiled.occurrence_segments,
                &compiled.occurrence_offsets,
                &compiled.segment_totals,
                existing.route_edge_index as usize,
                existing.progress_mm,
                hop as usize + 1,
            )
        });
        let Some(distance) = distance else {
            return Err(FreshAdmissionFailure::StopConstraint);
        };
        let lost = super::waiting::WaitingStopConstraint { distance, hop };
        reject_induced_stop(world, existing, existing_sequence, lost, admission.delta_s)?;
    }
    Ok(())
}

/// 已有车因这次生成多出停车点 `induced`；由此新增超出紧急制动的急停时拒绝生成。
fn reject_induced_stop(
    world: &mut crate::kernel::state::WorldState,
    existing: VehicleState,
    existing_sequence: u32,
    induced: super::waiting::WaitingStopConstraint,
    delta_s: f32,
) -> Result<(), FreshAdmissionFailure> {
    let Some(before) = proved_motion(world.read_complete(|world| {
        world
            .read_view()
            .placement_motion(existing, None, false, existing_sequence, None, &[])
    })?)?
    else {
        return Ok(());
    };
    let Some(after) = proved_motion(world.read_complete(|world| {
        world.read_view().placement_motion(
            existing,
            None,
            false,
            existing_sequence,
            Some(induced),
            &[],
        )
    })?)?
    else {
        return Ok(());
    };
    let Some(existing_profile) = world
        .binding
        .revision
        .traffic()
        .relations()
        .vehicle_profile(existing.profile)
    else {
        return Err(FreshAdmissionFailure::StopConstraint);
    };
    let exceeds = |motion| {
        projection_exceeds_emergency(
            existing.speed_mm_s,
            motion,
            existing_profile.emergency_decel(),
            delta_s,
        )
    };
    if !exceeds(before) && exceeds(after) {
        return Err(FreshAdmissionFailure::StopConstraint);
    }
    Ok(())
}

fn projection_exceeds_emergency(
    speed_mm_s: u32,
    motion: PlacementMotion,
    emergency_m_s2: f32,
    delta_s: f32,
) -> bool {
    if !motion.hard_clamped {
        return false;
    }
    let Some(min_travel_mm) = emergency_min_travel_mm(speed_mm_s, emergency_m_s2, delta_s) else {
        return true;
    };
    if motion.committed_travel_mm < min_travel_mm {
        return true;
    }
    let Some(floor_mm_s) = emergency_floor_mm_s(speed_mm_s, emergency_m_s2, delta_s) else {
        return true;
    };
    // 硬截断处必须能实际停稳；T 预约保留的提交速度不是准入所需的停止速度。
    floor_mm_s > 0
}

fn emergency_min_travel_mm(speed_mm_s: u32, emergency_m_s2: f32, delta_s: f32) -> Option<u32> {
    let speed_m_s = speed_mm_s as f32 / 1_000.0;
    if ![speed_m_s, emergency_m_s2, delta_s]
        .into_iter()
        .all(f32::is_finite)
        || emergency_m_s2 <= 0.0
        || delta_s <= 0.0
    {
        return None;
    }
    let travel_m = if speed_m_s <= emergency_m_s2 * delta_s {
        speed_m_s * speed_m_s / (2.0 * emergency_m_s2)
    } else {
        speed_m_s * delta_s - 0.5 * emergency_m_s2 * delta_s * delta_s
    };
    if !travel_m.is_finite() || travel_m < 0.0 {
        return None;
    }
    ceil_mm(f64::from(travel_m))
}

fn emergency_floor_mm_s(speed_mm_s: u32, emergency_m_s2: f32, delta_s: f32) -> Option<u32> {
    let drop_mm_s = f64::from(emergency_m_s2) * 1_000.0 * f64::from(delta_s);
    if !drop_mm_s.is_finite() || drop_mm_s < 0.0 {
        return None;
    }
    let speed = f64::from(speed_mm_s);
    if drop_mm_s >= speed {
        return Some(0);
    }
    let floor = (speed - drop_mm_s).ceil();
    if floor > f64::from(u32::MAX) {
        return None;
    }
    Some(floor as u32)
}

impl crate::kernel::phase::StepReadView<'_> {
    /// 准入候选名单在格点 `cell`（地址 `address`）上留下的两名车。
    ///
    /// 名单处于按需模式时，第一次读取把求值集合外、frontier 反向索引里的来源车并入
    /// 并缓存到名单失效。格点下标不存在返回 `Ok(None)`。按需求值的前提不成立（没有
    /// frontier、来源槽位与当前状态对不上、到达下界不可证明）返回 `Err(())`，调用方
    /// 按不可证明处理。
    pub(crate) fn contender_cell(
        self,
        cell: usize,
        address: crate::ConflictPassageAddress,
    ) -> Result<Option<ApproachFrontierCell>, ()> {
        let contenders = &self.derived.spawn_contenders;
        if cell >= contenders.cell_sources.heads.len() {
            return Ok(None);
        }
        // 假定新车已经加入时结论可能不同，既不用也不写已提交状态的缓存。
        let mut lazy = if contenders.lazy_cells && self.new_vehicle.is_none() {
            Some(contenders.lazy().ok_or(())?.lock().map_err(|_| ())?)
        } else {
            None
        };
        if let Some(value) = lazy.as_ref().and_then(|lazy| lazy.get(cell)) {
            return Ok(Some(value));
        }
        let mut value = ApproachFrontierCell::default();
        for source in contenders.cell_sources.iter(cell) {
            let state = self.vehicle_state(source.vehicle).ok_or(())?;
            self.count_approach(
                &mut value,
                &state,
                source.update_sequence,
                source.estimate,
                source.entry_mm,
            )?;
        }
        if contenders.lazy_cells {
            let frontier = self.contender_frontier.ok_or(())?;
            self.merge_lazy_cell_sources(frontier, address, &mut value)?;
        }
        if let Some(lazy) = lazy.as_mut() {
            // 缓存失败只影响下一次读取要不要重算，这次结果照样可用。
            let _ = lazy.remember(cell, value);
        }
        Ok(Some(value))
    }

    /// 把一辆来车计入格点；它被等候车辆挡住、越不过自己的 Gate 时不计入。
    fn count_approach(
        self,
        value: &mut ApproachFrontierCell,
        state: &VehicleState,
        update_sequence: u32,
        estimate: ApproachEstimate,
        entry_mm: u32,
    ) -> Result<(), ()> {
        let mut counted = *value;
        counted.insert_owner_reduced(state.handle, update_sequence, estimate);
        // 留不下名次的来车不必再看它的前车链。
        if counted == *value {
            return Ok(());
        }
        if !self.committed.conflict_eligibility.is_empty() {
            let horizon_ms = self.binding.policy_binding.horizon().ok_or(())?;
            let max_accel = self
                .binding
                .revision
                .traffic()
                .relations()
                .vehicle_profile(state.profile)
                .ok_or(())?
                .max_accel();
            if entry_mm >= held_entry_mm(self, state.into(), max_accel, horizon_ms) {
                return Ok(());
            }
        }
        *value = counted;
        Ok(())
    }

    /// 把求值集合外的来源车并入格点。每辆来源车的到达下界与 `contender_notes` 相同：
    /// 当前位置到这处出现记录的距离 = 缓存距离 − 同一条边上的进度差；已越过的不计，
    /// 证明时窗外的不计。
    fn merge_lazy_cell_sources(
        self,
        frontier: &FrontierMaintenance,
        address: crate::ConflictPassageAddress,
        value: &mut ApproachFrontierCell,
    ) -> Result<(), ()> {
        let horizon_ms = self.binding.policy_binding.horizon().ok_or(())?;
        let mask = &self.derived.spawn_contenders.reach_mask;
        frontier.for_each_cached_occurrence(address, |occurrence: CachedOccurrence| {
            let slot = occurrence.slot as usize;
            if mask
                .get(slot / 64)
                .is_some_and(|word| word & (1u64 << (slot % 64)) != 0)
            {
                return Ok(());
            }
            let handle = VehicleHandle::new(occurrence.slot, occurrence.generation);
            // 句柄过期、已完成或停车的车不再是来源，全量重建同样不计。槽位换了新车时，
            // 新车经过生命周期登记，已在求值集合里或已把旧缓存摘掉。
            let Some(state) = self
                .vehicle_state(handle)
                .filter(|state| state.status == VehicleStatus::Active)
            else {
                return Ok(());
            };
            // 求值集合外的 Active 车没有经历生命周期变化，槽位缓存必须还对得上当前状态。
            if state.route.index() != occurrence.route_index
                || state.route.generation() != occurrence.route_generation
                || state.route_edge_index != occurrence.edge
                || state.progress_mm < occurrence.progress_mm
            {
                return Err(());
            }
            let compiled = self.compiled_route(state.route).ok_or(())?;
            if compiled.conflicts.is_empty() && compiled.waiting.is_empty() {
                return Ok(());
            }
            let traveled = state.progress_mm - occurrence.progress_mm;
            let Some(distance_mm) = occurrence.distance_mm.checked_sub(traveled) else {
                return Ok(());
            };
            let profile = self
                .binding
                .revision
                .traffic()
                .relations()
                .vehicle_profile(state.profile)
                .ok_or(())?;
            let prepared = PreparedApproachEta::new(
                state.carry_um,
                state.speed_mm_s,
                profile.max_accel(),
                horizon_ms,
            )
            .ok_or(())?;
            let kinematic = prepared.lower_bound(u64::from(distance_mm));
            if kinematic == ApproachEstimate::OutsideHorizon {
                return Ok(());
            }
            let estimate = PreparedSignalApproach::new(self, &state, profile.emergency_decel())
                .apply(kinematic, distance_mm, horizon_ms);
            if estimate == ApproachEstimate::OutsideHorizon {
                return Ok(());
            }
            let Some(Some(update_sequence)) = self
                .derived
                .live_order_index
                .prepared_rank(&self.committed.live_order, handle)
            else {
                return Err(());
            };
            #[cfg(any(test, feature = "placement-fixtures"))]
            LAZY_SOURCES.with(|cell| cell.set(cell.get().saturating_add(1)));
            self.count_approach(value, &state, update_sequence, estimate, distance_mm)
        })
    }
}
