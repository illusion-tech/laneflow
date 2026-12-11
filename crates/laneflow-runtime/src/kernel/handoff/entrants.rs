//! 从已提交的车身和实际行驶路径，证明外部横移候选两侧的潜在进入者能否停车。
mod active;
use active::{ActiveApproach, PathDistance};
use laneflow_static_contract::LaneEdgeOrdinal;
use laneflow_static_network::{
    BoundedDistance, SharedNetworkRevision, StationAddress, StationCandidates,
};
use thiserror::Error;

use super::braking::{service_stop_distance_um, stop_from_cursor_mm};
use super::execution::{
    ActiveRouteHandoff, HandoffGrants, HandoffProtection, PreparedRouteHandoff,
};
use crate::kernel::occupancy::OccupancyScratch;
use crate::kernel::phase::StepReadView;
use crate::kernel::state::WorldState;
use crate::kernel::tables::{CompiledRoute, distance_to_occurrence_progress};
use crate::kernel::tick::MotionReach;
use crate::{VehicleHandle, VehicleState, VehicleStatus};

/// 一辆可能妨碍外部横移候选的已提交车辆。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RouteHandoffEntrant {
    /// 本世界中的活动车辆。
    pub vehicle: VehicleHandle,
    /// 普通车取整数车头到入口的路线距离。换道车取当前姿态到可能首次触及的行程下界（毫米）。
    pub distance_mm: u32,
    /// 当前占用或沿本车路线接近的证明结果。
    pub reason: RouteHandoffEntrantReason,
}

/// 不能证明外部横移候选可由该车让行的原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RouteHandoffEntrantReason {
    /// 整数毫米车身触及该侧的物理闭区间，车尾越过闭端所在毫米后清空。
    Occupied,
    /// 前方区间的距离不足以按服务减速度留出反应时间和最小间距，或停止距离未证。
    CannotStop {
        /// 从与 `distance_mm` 相同的拍初位置到预计停点所需的毫米数，向上取整。
        /// 缺少有效制动参数或行程无法表示时为 None。
        required_mm: Option<u64>,
        /// 本拍运动上界也未排除到达；单拍不可达的车辆仍可能需要提前制动。
        may_reach_this_tick: bool,
    },
}

/// 按世界提交的车辆更新顺序，各侧取首个占用或不能证明安全停车的进入者。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RouteHandoffEntrants {
    /// 顺序为源、目标。各侧独立判定，同一车辆可能阻挡两侧。
    pub side_blockers: [Option<RouteHandoffEntrant>; 2],
    /// 已访问的 live 车辆槽、边地址查询、额外路线距离分段及有界横移几何查询的合计。
    pub work: u32,
}

/// 进入者检查未能完成。已完成的部分不能用作通行许可。
#[derive(Clone, Copy, Debug, Eq, PartialEq, Error)]
pub enum RouteHandoffEntrantError {
    /// 剩余预算不足以执行下一次查询。
    #[error("进入者检查预算不足，已使用 {work} 项")]
    Budget {
        /// 已完成工作量。
        work: u32,
    },
    /// 已提交的车辆、车型或已编译路线缺失，或无法表示所需距离。
    #[error("进入者检查缺少完整状态或距离，已使用 {work} 项")]
    Invariant {
        /// 已完成工作量。
        work: u32,
    },
}

struct Work {
    used: u32,
    limit: u32,
}

impl Work {
    fn charge(&mut self, n: u32) -> Result<(), RouteHandoffEntrantError> {
        if n > self.limit - self.used {
            return Err(RouteHandoffEntrantError::Budget { work: self.used });
        }
        self.used += n;
        Ok(())
    }

    fn invariant(&self) -> RouteHandoffEntrantError {
        RouteHandoffEntrantError::Invariant { work: self.used }
    }
}

struct Approach<'a> {
    route: &'a CompiledRoute,
    vehicle: VehicleState,
    required_mm: Option<u64>,
    reach: Option<MotionReach>,
}

// 物理边的所有出现按路线下标相邻。取前后最近两次即可：更早的一次离车尾更远，
// 更晚的一次离车头更远。区间已在当前边身后时仍须保留下一圈的入口。
fn adjacent_occurrences(
    index: &[(LaneEdgeOrdinal, u32)],
    edge: LaneEdgeOrdinal,
    cursor: u32,
    front_mm: u32,
    [lo, hi]: [u32; 2],
) -> (Option<u32>, Option<u32>) {
    let slot = index.partition_point(|&(e, i)| (e.raw(), i) < (edge.raw(), cursor));
    let at = |slot: usize| index.get(slot).filter(|(e, _)| *e == edge).map(|&(_, i)| i);
    let mut behind = slot.checked_sub(1).and_then(at);
    let mut ahead = at(slot);
    if ahead == Some(cursor) {
        if front_mm >= hi {
            behind = Some(cursor);
        }
        if front_mm > lo {
            ahead = at(slot + 1);
        }
    }
    (behind, ahead)
}

/// 沿已编译路线求局部距离。额外跨过的每个完整分段在遍历前扣费。
fn distance_mm(
    route: &CompiledRoute,
    from: (u32, u32),
    to: (u32, u32),
    work: &mut Work,
) -> Result<BoundedDistance, RouteHandoffEntrantError> {
    let first = from.0 as usize;
    let last = to.0 as usize;
    let segments = &route.occurrence_segments;
    let start = segments.get(first).ok_or_else(|| work.invariant())?;
    let end = segments.get(last).ok_or_else(|| work.invariant())?;
    let spanned = end.checked_sub(*start).ok_or_else(|| work.invariant())?;
    work.charge(spanned.saturating_sub(1))?;
    distance_to_occurrence_progress(
        segments,
        &route.occurrence_offsets,
        &route.segment_totals,
        first,
        from.1,
        last,
        to.1,
    )
    .ok_or_else(|| work.invariant())
}

impl<'a> Approach<'a> {
    fn new(
        state: StepReadView<'a>,
        vehicle: VehicleState,
        work: &Work,
    ) -> Result<Self, RouteHandoffEntrantError> {
        let dt = state.binding.config.fixed_delta_time_ms();
        let route = state
            .compiled_route(vehicle.route)
            .ok_or_else(|| work.invariant())?;
        let profile = state
            .binding
            .revision
            .traffic()
            .relations()
            .vehicle_profile(vehicle.profile)
            .ok_or_else(|| work.invariant())?;
        Ok(Self {
            route,
            vehicle,
            required_mm: stop_from_cursor_mm(
                service_stop_distance_um(
                    vehicle.speed_mm_s,
                    dt,
                    profile.comfort_decel(),
                    profile.min_gap_mm(),
                ),
                vehicle.carry_um,
            ),
            reach: MotionReach::from_tick(
                vehicle.speed_mm_s,
                profile.max_accel(),
                dt as f32 / 1_000.0,
            ),
        })
    }
    fn ordinary_at(
        &self,
        address: StationAddress,
        work: &mut Work,
    ) -> Result<Option<RouteHandoffEntrant>, RouteHandoffEntrantError> {
        let state = self.vehicle;
        let cursor = state.route_edge_index;
        let front = (cursor, state.progress_mm);
        let [lo, hi] = address.progress_mm;
        let current = self
            .route
            .edges
            .get(cursor as usize)
            .ok_or_else(|| work.invariant())?;
        let occupied = || {
            Some(RouteHandoffEntrant {
                vehicle: state.handle,
                distance_mm: 0,
                reason: RouteHandoffEntrantReason::Occupied,
            })
        };
        if *current == address.edge && (lo..=hi).contains(&state.progress_mm) {
            return Ok(occupied());
        }
        let (behind, ahead) = adjacent_occurrences(
            &self.route.edge_occurrence_index,
            address.edge,
            cursor,
            state.progress_mm,
            [lo, hi],
        );
        if let Some(index) = behind
            && let BoundedDistance::Finite(mm) = distance_mm(self.route, (index, hi), front, work)?
            && mm <= state.length_mm
        {
            return Ok(occupied());
        }
        let Some(index) = ahead else { return Ok(None) };
        let distance_mm = match distance_mm(self.route, front, (index, lo), work)? {
            BoundedDistance::Finite(mm) => mm,
            BoundedDistance::BeyondFinite => {
                // 已知整数路长至少为 u32::MAX + 1 毫米。停车界使用同一车头原点。
                if self
                    .required_mm
                    .is_some_and(|stop| stop <= u64::from(u32::MAX) + 1)
                {
                    return Ok(None);
                }
                return Err(work.invariant());
            }
        };
        // 前杠在前驱边末端时，同一接缝也属于后一边从零开始的闭区间。
        if distance_mm == 0 {
            return Ok(occupied());
        }
        self.braking_blocker(u64::from(distance_mm), work)
    }

    fn braking_blocker(
        &self,
        distance_mm: u64,
        work: &Work,
    ) -> Result<Option<RouteHandoffEntrant>, RouteHandoffEntrantError> {
        if self.required_mm.is_some_and(|stop| distance_mm >= stop) {
            return Ok(None);
        }
        // MotionReach 从实际车头起算。距离向下取整，避免排除仍可能在本拍触及的进入者。
        let distance_mm = u32::try_from(distance_mm).map_err(|_| work.invariant())?;
        let reach_distance_mm = distance_mm.saturating_sub(u32::from(self.vehicle.carry_um != 0));
        let may_reach_this_tick = self.reach.is_none_or(|r| !r.excludes(reach_distance_mm));
        Ok(Some(RouteHandoffEntrant {
            vehicle: self.vehicle.handle,
            distance_mm,
            reason: RouteHandoffEntrantReason::CannotStop {
                required_mm: self.required_mm,
                may_reach_this_tick,
            },
        }))
    }

    fn at(
        &self,
        active: Option<&ActiveApproach<'_>>,
        address: StationAddress,
        work: &mut Work,
    ) -> Result<Option<RouteHandoffEntrant>, RouteHandoffEntrantError> {
        work.charge(1)?;
        match active {
            Some(path) => match path.distance_to(self.route, address, work)? {
                Some(PathDistance::Occupied) => Ok(Some(RouteHandoffEntrant {
                    vehicle: self.vehicle.handle,
                    distance_mm: 0,
                    reason: RouteHandoffEntrantReason::Occupied,
                })),
                Some(PathDistance::Ahead(mm)) => self.braking_blocker(mm, work),
                None => Ok(None),
            },
            None => self.ordinary_at(address, work),
        }
    }

    fn on_side(
        &self,
        active: Option<&ActiveApproach<'_>>,
        side: &StationCandidates,
        work: &mut Work,
    ) -> Result<Option<RouteHandoffEntrant>, RouteHandoffEntrantError> {
        let mut nearest: Option<RouteHandoffEntrant> = None;
        for address in side.addresses() {
            if let Some(blocker) = self.at(active, address, work)? {
                if blocker.reason == RouteHandoffEntrantReason::Occupied {
                    return Ok(Some(blocker));
                }
                if nearest.is_none_or(|other| blocker.distance_mm < other.distance_mm) {
                    nearest = Some(blocker);
                }
            }
        }
        Ok(nearest)
    }
}

pub(super) fn check_entrants(
    state: &WorldState,
    sides: [Option<&StationCandidates>; 2],
    work_limit: u32,
) -> Result<RouteHandoffEntrants, RouteHandoffEntrantError> {
    check_other_entrants(state.read_view(), sides, work_limit, None, &[], None, None)
}

fn protection_address(revision: &SharedNetworkRevision, p: &HandoffProtection) -> StationAddress {
    let length = revision.traffic().lane_lengths_millimetres()[p.edge.index()];
    // 源、目标扫过在车道末端包含物理切点。下游保护始终按半开区间计。
    let hi = if p.role != 4 && p.end_mm == length {
        length
    } else {
        p.end_mm - 1
    };
    StationAddress {
        edge: p.edge,
        progress_mm: [p.start_mm, hi],
    }
}

pub(in crate::kernel) struct SelectedMotionDistances {
    pub(in crate::kernel) route_end: BoundedDistance,
    pub(in crate::kernel) parking: Option<(crate::ParkingReservation, BoundedDistance)>,
    pub(in crate::kernel) parking_brake: Option<BoundedDistance>,
    pub(in crate::kernel) protection: Option<u32>,
}

/// 沿已选轨迹计算到终点、停车入口和他车保护的距离。
pub(in crate::kernel) fn selected_motion_distances<'a>(
    state: StepReadView<'a>,
    route: &'a CompiledRoute,
    record: &ActiveRouteHandoff,
    prepared: Option<&PreparedRouteHandoff>,
    parking_binding: Option<crate::ParkingBinding>,
) -> Result<SelectedMotionDistances, RouteHandoffEntrantError> {
    let mut work = Work {
        used: 0,
        limit: u32::MAX,
    };
    let vehicle = state
        .vehicle_state(record.vehicle)
        .ok_or_else(|| work.invariant())?;
    let selected = record
        .selected_path(state, route, vehicle, prepared)
        .ok_or_else(|| work.invariant())?;
    let route_end = selected
        .route_end_distance(route)
        .ok_or_else(|| work.invariant())?;
    let (cursor, progress) = selected.terminal_front;
    let parking = state
        .parking_stop_distance(
            route,
            vehicle.route,
            (cursor as usize, progress),
            parking_binding,
        )
        .ok_or_else(|| work.invariant())?;
    let parking_brake = parking.and_then(|(_, suffix)| {
        let lower = selected.distance_with_suffix(suffix);
        (!matches!(lower, BoundedDistance::Finite(0))).then_some(lower)
    });
    let parking = parking.map(|(reservation, suffix)| {
        (
            reservation,
            u32::try_from(selected.clearance_remaining_mm)
                .map_or(BoundedDistance::BeyondFinite, |mm| suffix.add_u32(mm)),
        )
    });
    let distances = |protection| SelectedMotionDistances {
        route_end,
        parking_brake,
        parking,
        protection,
    };
    let mut protections = state
        .handoff_reservations()
        .filter(|h| h.vehicle != record.vehicle)
        .flat_map(|h| &h.protections)
        .filter(|p| matches!(p.role, 1 | 2 | 4))
        .peekable();
    if protections.peek().is_none() {
        return Ok(distances(None));
    }
    let path = ActiveApproach::from_path(
        selected,
        record,
        vehicle,
        prepared.is_some(),
        None,
        &mut work,
    )?;
    let mut nearest: Option<u32> = None;
    for p in protections {
        work.charge(1)?;
        let address = protection_address(&state.binding.revision, p);
        let distance = match path.distance_to(route, address, &mut work)? {
            Some(PathDistance::Occupied | PathDistance::Ahead(0)) => {
                return Ok(distances(Some(0)));
            }
            Some(PathDistance::Ahead(mm)) => u32::try_from(mm).unwrap_or(u32::MAX),
            None => continue,
        };
        nearest = Some(nearest.map_or(distance, |old| old.min(distance)));
    }
    Ok(distances(nearest))
}

pub(super) fn selected_entrant_blocks<'p>(
    state: StepReadView<'_>,
    record: &ActiveRouteHandoff,
    prepared: &PreparedRouteHandoff,
    protections: impl Iterator<Item = &'p HandoffProtection>,
) -> Result<bool, RouteHandoffEntrantError> {
    let mut protections = protections
        .filter(|p| matches!(p.role, 1 | 2 | 4))
        .peekable();
    if protections.peek().is_none() {
        return Ok(false);
    }
    let mut work = Work {
        used: 0,
        limit: u32::MAX,
    };
    let vehicle = state
        .vehicle_state(record.vehicle)
        .ok_or_else(|| work.invariant())?;
    let approach = Approach::new(state, vehicle, &work)?;
    let selected = ActiveApproach::new(state, record, Some(prepared), &approach, &mut work)?;
    for p in protections {
        let address = protection_address(&state.binding.revision, p);
        if approach.at(Some(&selected), address, &mut work)?.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// 步进内部进入者检查的可复用暂存：按边的上游距离表与候选车辆。
#[derive(Debug, Default)]
pub(crate) struct EntrantScratch {
    /// 各边最近一次写入距离时的代次，与 `distance` 同长。
    stamp: Vec<u32>,
    /// 从该边起点到最近检查边起点的路网最短距离（毫米）。
    distance: Vec<u64>,
    generation: u32,
    /// 已收入的边，按首次收入或距离变短的次序；可能重复。
    queue: Vec<LaneEdgeOrdinal>,
    candidates: Vec<(u32, VehicleHandle)>,
}

impl EntrantScratch {
    #[cfg(any(test, feature = "execution-evidence"))]
    pub(crate) fn retained_logical_bytes(&self) -> u64 {
        crate::kernel::state::vec_bytes(&self.stamp)
            + crate::kernel::state::vec_bytes(&self.distance)
            + crate::kernel::state::vec_bytes(&self.queue)
            + crate::kernel::state::vec_bytes(&self.candidates)
    }

    /// 取新代次并备好按边的表。分配失败时返回 None。
    fn begin(&mut self, edges: usize) -> Option<()> {
        if self.stamp.len() < edges {
            self.stamp.try_reserve(edges - self.stamp.len()).ok()?;
            self.distance
                .try_reserve(edges.saturating_sub(self.distance.len()))
                .ok()?;
            self.stamp.resize(edges, 0);
            self.distance.resize(edges, 0);
        }
        self.generation = self.generation.wrapping_add(1);
        if self.generation == 0 {
            self.stamp.fill(0);
            self.generation = 1;
        }
        self.queue.clear();
        self.candidates.clear();
        Some(())
    }

    /// 收入一条边：首次收入或距离变短时写入并入队。分配失败或越界时返回 None。
    fn relax(&mut self, edge: LaneEdgeOrdinal, distance: u64) -> Option<()> {
        let index = edge.index();
        let stamp = self.stamp.get_mut(index)?;
        let old = self.distance.get_mut(index)?;
        if *stamp == self.generation && *old <= distance {
            return Some(());
        }
        *stamp = self.generation;
        *old = distance;
        self.queue.try_reserve(1).ok()?;
        self.queue.push(edge);
        Some(())
    }

    fn push(&mut self, candidate: (u32, VehicleHandle)) -> Option<()> {
        self.candidates.try_reserve(1).ok()?;
        self.candidates.push(candidate);
        Some(())
    }
}

/// 步进内部查找候选车所需的暂存与机动反向表。
pub(super) struct EntrantSearch<'a> {
    pub(super) scratch: &'a mut EntrantScratch,
    pub(super) upstream: &'a OccupancyScratch,
}

/// 任一车辆仍可能不能证明停住的最远距离：拍初最大车速配合各车型的制动参数。
/// 任一车型缺少有效制动参数，或上界超出整数毫米路长时返回 None。
fn stopping_reach_mm(state: StepReadView<'_>) -> Option<u64> {
    let dt = state.binding.config.fixed_delta_time_ms();
    let speed = state.derived.occupancy.max_speed_mm_s();
    let relations = state.binding.revision.traffic().relations();
    let mut reach = 0u64;
    let mut raw = 0;
    while let Some(profile) = relations.vehicle_profile(
        laneflow_static_contract::VehicleProfileOrdinal::from_raw(raw),
    ) {
        // 停车距离随速度单调增加；车头余数按最大值计入。
        let stop = stop_from_cursor_mm(
            service_stop_distance_um(speed, dt, profile.comfort_decel(), profile.min_gap_mm()),
            999,
        )?;
        reach = reach.max(stop);
        raw += 1;
    }
    (reach <= u64::from(u32::MAX)).then_some(reach)
}

/// 收集可能成为进入者的车辆并去重，次序确定：车身触及检查边或其下一边的车，车头在
/// 上游且到检查边起点的路网最短距离不超过停车上界的车，以及选定了横移轨迹的车。
///
/// 路线相邻两边是车道后继或机动 transition。两种关系都向上游搜索，所以沿本车路线到
/// 区间入口的距离不短于搜索得到的最短距离。占用检查边的车在该边上有占用记录；例外是
/// 车尾恰在边末端，占用记录只从下一边的零进度开始，而区间的闭端仍判为占用。
/// 因此可能返回阻挡的普通车都在候选内。前提不满足或分配失败时返回 None，
/// 调用方改为逐车检查。
fn collect_candidates(
    state: StepReadView<'_>,
    seeds: impl Iterator<Item = LaneEdgeOrdinal>,
    search: EntrantSearch<'_>,
) -> Option<()> {
    let EntrantSearch { scratch, upstream } = search;
    let occupancy = &state.derived.occupancy;
    if !occupancy.built_from(
        state.binding.world_generation,
        state.committed.observation_state_sequence,
    ) {
        return None;
    }
    let reach = stopping_reach_mm(state)?;
    let traffic = state.binding.revision.traffic();
    let lengths = traffic.lane_lengths_millimetres();
    if !upstream.maneuver_upstream_ready(lengths.len()) {
        return None;
    }
    scratch.begin(lengths.len())?;
    for edge in seeds {
        scratch.relax(edge, 0)?;
    }
    let seed_count = scratch.queue.len();
    let mut head = 0;
    while let Some(&edge) = scratch.queue.get(head) {
        head += 1;
        // 前驱上的车头到本边起点至少还有这段距离；超出停车上界的前驱不必收入。
        let ahead = scratch.distance[edge.index()];
        if ahead > reach {
            continue;
        }
        let lanes = traffic.predecessors(edge)?.iter().copied();
        let maneuvers = upstream.maneuver_upstream(edge).iter();
        for predecessor in lanes.chain(maneuvers.map(|&raw| LaneEdgeOrdinal::from_raw(raw))) {
            let length = u64::from(*lengths.get(predecessor.index())?);
            scratch.relax(predecessor, ahead + length)?;
        }
    }
    // 车尾恰在检查边末端的车只在下一边上有记录。队列前段就是检查边；这里只取车辆，
    // 不从下一边继续搜索。
    for index in 0..seed_count {
        let edge = scratch.queue[index];
        let lanes = traffic.successors(edge)?.iter().copied();
        let maneuvers = traffic.maneuvers().transition_candidates(edge)?.iter();
        for next in lanes.chain(maneuvers.map(|candidate| candidate.successor())) {
            for candidate in occupancy.edge_sequenced_vehicles(next) {
                scratch.push(candidate)?;
            }
        }
    }
    for index in 0..scratch.queue.len() {
        let edge = scratch.queue[index];
        for candidate in occupancy.edge_sequenced_vehicles(edge) {
            scratch.push(candidate)?;
        }
    }
    let selected = state
        .committed
        .handoffs
        .iter()
        .chain(state.handoff_grants.into_iter().flat_map(|g| &g.records))
        .map(|record| record.vehicle);
    for vehicle in selected {
        scratch.push((u32::MAX, vehicle))?;
    }
    let candidates = &mut scratch.candidates;
    candidates.sort_unstable_by_key(|&(sequence, handle)| (handle.index(), sequence));
    candidates.dedup_by(|later, earlier| later.1 == earlier.1);
    candidates.sort_unstable_by_key(|&(sequence, handle)| (sequence, handle.index()));
    Some(())
}

/// 检查一辆车能否妨碍两侧或下游保护，补上尚未找到的阻挡。
fn check_vehicle(
    state: StepReadView<'_>,
    handle: VehicleHandle,
    sides: [Option<&StationCandidates>; 2],
    protections: &[HandoffProtection],
    side_blockers: &mut [Option<RouteHandoffEntrant>; 2],
    work: &mut Work,
) -> Result<(), RouteHandoffEntrantError> {
    let v = state
        .committed
        .vehicles
        .state(handle)
        .ok_or_else(|| work.invariant())?;
    if v.status != VehicleStatus::Active {
        return Ok(());
    }
    let approach = Approach::new(state, v, work)?;
    let active = state
        .selected_handoff(handle)
        .map(|(r, p)| ActiveApproach::new(state, r, p, &approach, work))
        .transpose()?;
    for (blocker, side) in side_blockers.iter_mut().zip(sides) {
        if blocker.is_none()
            && let Some(side) = side
        {
            *blocker = approach.on_side(active.as_ref(), side, work)?;
        }
    }
    if side_blockers[1].is_none() {
        for p in protections.iter().filter(|p| p.role == 4) {
            // 下游保护为非空半开区间；站位查询的上下界均包含在内。
            if let Some(blocker) = approach.at(
                active.as_ref(),
                StationAddress {
                    edge: p.edge,
                    progress_mm: [p.start_mm, p.end_mm - 1],
                },
                work,
            )? {
                side_blockers[1] = Some(blocker);
                break;
            }
        }
    }
    Ok(())
}

/// 检查除 `owner` 外的潜在进入者。
///
/// 给出 `search` 时只检查 [`collect_candidates`] 收集的候选车，`work` 只计实际访问。
/// 各侧报告的阻挡车可能与逐车检查不同，步进内部只用阻挡是否存在。前提不满足时与
/// 不给 `search` 相同，按 live 顺序逐车检查。
pub(super) fn check_other_entrants(
    state: StepReadView<'_>,
    sides: [Option<&StationCandidates>; 2],
    work_limit: u32,
    owner: Option<VehicleHandle>,
    protections: &[HandoffProtection],
    prior: Option<&HandoffGrants>,
    search: Option<EntrantSearch<'_>>,
) -> Result<RouteHandoffEntrants, RouteHandoffEntrantError> {
    let mut work = Work {
        used: 0,
        limit: work_limit,
    };
    let state = StepReadView {
        handoff_grants: prior,
        ..state
    };
    let mut side_blockers = [None; 2];
    let done = |blockers: &[Option<RouteHandoffEntrant>; 2]| {
        (0..2).all(|i| {
            (sides[i].is_none() && (i != 1 || protections.is_empty())) || blockers[i].is_some()
        })
    };
    let sparse = search.and_then(|EntrantSearch { scratch, upstream }| {
        let seeds = sides
            .into_iter()
            .flatten()
            .flat_map(StationCandidates::addresses)
            .map(|address| address.edge)
            .chain(protections.iter().filter(|p| p.role == 4).map(|p| p.edge));
        let search = EntrantSearch {
            scratch: &mut *scratch,
            upstream,
        };
        collect_candidates(state, seeds, search)?;
        Some(&scratch.candidates)
    });
    #[cfg(test)]
    let sparse_visits = sparse.map(Vec::len);
    let mut visit = |handle: VehicleHandle| -> Result<bool, RouteHandoffEntrantError> {
        if done(&side_blockers) {
            return Ok(false);
        }
        work.charge(1)?;
        if Some(handle) != owner {
            check_vehicle(
                state,
                handle,
                sides,
                protections,
                &mut side_blockers,
                &mut work,
            )?;
        }
        Ok(true)
    };
    match sparse {
        Some(candidates) => {
            for &(_, handle) in candidates {
                if !visit(handle)? {
                    break;
                }
            }
        }
        None => {
            for &handle in &state.committed.live_order {
                if !visit(handle)? {
                    break;
                }
            }
        }
    }
    #[cfg(test)]
    if let Some(candidates) = sparse_visits {
        // 对照逐车检查：候选集必须覆盖每一侧的全部阻挡。
        SPARSE_ENTRANT_CHECKS.with(|c| {
            let (checks, total) = c.get();
            c.set((checks + 1, total + candidates as u64));
        });
        let full = check_other_entrants(state, sides, work_limit, owner, protections, prior, None)
            .expect("full entrant scan completes whenever the sparse check does");
        assert_eq!(
            full.side_blockers.map(|b| b.is_some()),
            side_blockers.map(|b| b.is_some()),
            "sparse entrant candidates missed a blocker"
        );
    }
    Ok(RouteHandoffEntrants {
        side_blockers,
        work: work.used,
    })
}

#[cfg(test)]
thread_local! {
    /// 本线程走候选路径的检查次数与候选车辆总数。
    pub(crate) static SPARSE_ENTRANT_CHECKS: core::cell::Cell<(u64, u64)> =
        const { core::cell::Cell::new((0, 0)) };
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kernel::placement_admission_tests::{install_dt, register_named, revision};
    use crate::{RouteHandle, TrafficWorld, VehicleSpawnInput};
    use laneflow_compiler::{LaneEdgeInput, LaneEdgeReference};
    use laneflow_static_contract::VehicleProfileOrdinal;

    fn cyclic_route() -> (TrafficWorld, RouteHandle) {
        let ns = "runtime/handoff-entrants";
        let revision = revision(ns, |module| {
            for (key, next) in [("a", "b"), ("b", "c"), ("c", "a")] {
                module
                    .add_lane_edge(LaneEdgeInput {
                        lane_edge_key: key,
                        length_meters: 10.0,
                        speed_limit_meters_per_second: 10.0,
                        successors: &[LaneEdgeReference::local(next)],
                    })
                    .unwrap();
            }
        });
        let mut world = install_dt(revision, 100);
        let route = register_named(&mut world, ns, &["a", "b", "c", "a"]);
        (world, route)
    }

    #[test]
    fn a_front_on_the_predecessor_touches_the_successor_even_with_no_stopping_gap() {
        let (mut world, route) = cyclic_route();
        let v = world
            .spawn_vehicle(VehicleSpawnInput::new(
                VehicleProfileOrdinal::from_raw(0),
                route,
                0,
                10_000,
                0,
            ))
            .unwrap();
        let route = world.state.compiled_route(route).unwrap();
        let vehicle = world.state.vehicle_state(v).unwrap();
        assert_eq!(
            (
                vehicle.route_edge_index,
                vehicle.progress_mm,
                vehicle.carry_um
            ),
            (0, 10_000, 0)
        );
        let mut approach = Approach {
            route,
            vehicle,
            required_mm: stop_from_cursor_mm(service_stop_distance_um(0, 100, 2.0, 0), 0),
            reach: MotionReach::from_tick(0, 1.5, 0.1),
        };
        assert_eq!(approach.required_mm, Some(0));
        let mut work = Work { used: 0, limit: 6 };
        let address = StationAddress {
            edge: route.edges[1],
            progress_mm: [0, 100],
        };
        assert_eq!(
            approach.at(None, address, &mut work).unwrap(),
            Some(RouteHandoffEntrant {
                vehicle: v,
                distance_mm: 0,
                reason: RouteHandoffEntrantReason::Occupied,
            })
        );
        approach.vehicle.progress_mm -= 1;
        approach.vehicle.carry_um = 999;
        approach.required_mm = stop_from_cursor_mm(Some(0), 999);
        assert_eq!(approach.at(None, address, &mut work).unwrap(), None);
        approach.required_mm = stop_from_cursor_mm(Some(2_000_000), 999);
        let blocker = approach.at(None, address, &mut work).unwrap().unwrap();
        assert_eq!(blocker.distance_mm, 1);
        assert_eq!(
            blocker.reason,
            RouteHandoffEntrantReason::CannotStop {
                required_mm: Some(2_001),
                may_reach_this_tick: true,
            }
        );
        // 物理可达上界 57.5 mm。从整数原点距入口 58 mm，正余数时本拍仍可能触及。
        approach.vehicle.progress_mm = 10_000 - 58;
        for (carry_um, expected) in [(0, false), (999, true)] {
            approach.vehicle.carry_um = carry_um;
            approach.required_mm = stop_from_cursor_mm(Some(2_000_000), carry_um);
            let blocker = approach.at(None, address, &mut work).unwrap().unwrap();
            assert_eq!(blocker.distance_mm, 58);
            assert!(
                matches!(blocker.reason, RouteHandoffEntrantReason::CannotStop {
                may_reach_this_tick, ..
            } if may_reach_this_tick == expected)
            );
        }
    }

    #[test]
    fn a_tail_clears_the_closed_end_before_checking_the_next_lap_stop_point() {
        let (mut world, route) = cyclic_route();
        let v = world
            .spawn_vehicle(
                VehicleSpawnInput::new(VehicleProfileOrdinal::from_raw(0), route, 0, 6_000, 0)
                    .with_open_entrance(),
            )
            .unwrap();
        let route = world.state.compiled_route(route).unwrap();
        let mut approach = Approach {
            route,
            vehicle: world.state.vehicle_state(v).unwrap(),
            required_mm: Some(25_000),
            reach: MotionReach::from_tick(0, 1.5, 0.1),
        };
        let mut work = Work { used: 0, limit: 12 };
        let mut address = StationAddress {
            edge: route.edges[0],
            progress_mm: [1_000, 1_500],
        };
        for carry_um in [0, 1, 999] {
            approach.vehicle.carry_um = carry_um;
            assert_eq!(
                approach
                    .at(None, address, &mut work)
                    .unwrap()
                    .unwrap()
                    .reason,
                RouteHandoffEntrantReason::Occupied
            );
        }
        // 尾部进入下一毫米。本圈已清空，从整数车头到下一圈的入口仍有 24,999 mm。
        approach.vehicle.progress_mm += 1;
        approach.vehicle.carry_um = 1;
        approach.required_mm = stop_from_cursor_mm(Some(24_999_000), 1);
        let blocked = approach.at(None, address, &mut work).unwrap().unwrap();
        assert_eq!(blocked.distance_mm, 24_999);
        assert_eq!(
            blocked.reason,
            RouteHandoffEntrantReason::CannotStop {
                required_mm: Some(25_000),
                may_reach_this_tick: false,
            }
        );
        // 相等允许；无制动参数时仍不能证明让行。
        approach.required_mm = stop_from_cursor_mm(Some(24_998_999), 1);
        assert_eq!(approach.required_mm, Some(u64::from(blocked.distance_mm)));
        assert_eq!(approach.at(None, address, &mut work).unwrap(), None);
        approach.required_mm = None;
        assert_eq!(
            approach
                .at(None, address, &mut work)
                .unwrap()
                .unwrap()
                .reason,
            RouteHandoffEntrantReason::CannotStop {
                required_mm: None,
                may_reach_this_tick: false
            }
        );

        // 前杠已跨两条短边。车尾落在 a 的闭端毫米中仍然占用。
        address.progress_mm = [9_000, 9_700];
        approach.vehicle.route_edge_index = 2;
        approach.vehicle.progress_mm = 100;
        approach.vehicle.length_mm = 10_400;
        for carry_um in [0, 999] {
            approach.vehicle.carry_um = carry_um;
            assert_eq!(
                approach
                    .at(None, address, &mut work)
                    .unwrap()
                    .unwrap()
                    .reason,
                RouteHandoffEntrantReason::Occupied
            );
        }
        approach.vehicle.progress_mm += 1;
        assert_eq!(
            approach
                .at(None, address, &mut work)
                .unwrap()
                .unwrap()
                .distance_mm,
            18_899
        );
        assert_eq!(work.used, 9);
        work.limit = work.used;
        assert_eq!(
            approach.at(None, address, &mut work),
            Err(RouteHandoffEntrantError::Budget { work: 9 })
        );
    }

    /// 把一辆车放到路线各处，逐车判为阻挡时，候选集必须含有它。返回判为阻挡的次数。
    fn assert_candidates_cover_blockers(
        revision: &std::sync::Arc<SharedNetworkRevision>,
        namespace: &str,
        keys: &[&str],
        seeds: &[LaneEdgeOrdinal],
    ) -> usize {
        let traffic = revision.traffic();
        let lengths = traffic.lane_lengths_millimetres();
        let body = traffic
            .relations()
            .vehicle_profile(VehicleProfileOrdinal::from_raw(0))
            .unwrap()
            .length_mm();
        let mut blocked = 0;
        for edge_index in 0..keys.len() as u32 {
            for speed in [0, 5_000, 10_000] {
                for progress in [0, 1, body - 1, body, body + 1, 7_000, 9_999, 10_000] {
                    let mut world = install_dt(std::sync::Arc::clone(revision), 100);
                    let route = register_named(&mut world, namespace, keys);
                    let input = VehicleSpawnInput::new(
                        VehicleProfileOrdinal::from_raw(0),
                        route,
                        edge_index,
                        progress,
                        speed,
                    );
                    if world.spawn_vehicle(input.with_open_entrance()).is_err() {
                        continue;
                    }
                    world.state.rebuild_occupancy_index().unwrap();
                    world
                        .state
                        .workspace
                        .occupancy_scratch
                        .ensure_maneuver_upstream(traffic)
                        .unwrap();
                    for &edge in seeds {
                        let mut scratch = EntrantScratch::default();
                        let view = world.state.read_view();
                        collect_candidates(
                            view,
                            core::iter::once(edge),
                            EntrantSearch {
                                scratch: &mut scratch,
                                upstream: &world.state.workspace.occupancy_scratch,
                            },
                        )
                        .expect("sparse search is ready");
                        let handle = view.committed.live_order[0];
                        let vehicle = world.state.vehicle_state(handle).unwrap();
                        let mut work = Work {
                            used: 0,
                            limit: u32::MAX,
                        };
                        let approach = Approach::new(view, vehicle, &work).unwrap();
                        let length = lengths[edge.index()];
                        for progress_mm in [[0, 0], [0, length], [length - 1, length], [500, 600]] {
                            let address = StationAddress { edge, progress_mm };
                            if approach.at(None, address, &mut work).unwrap().is_none() {
                                continue;
                            }
                            blocked += 1;
                            assert!(
                                scratch.candidates.iter().any(|&(_, h)| h == handle),
                                "missed vehicle on edge {edge_index} at {progress} mm, \
                                 speed {speed}, checking {address:?}"
                            );
                        }
                    }
                }
            }
        }
        blocked
    }

    #[test]
    fn candidates_cover_a_rear_resting_on_the_closed_end_of_the_checked_edge() {
        let ns = "runtime/handoff-entrants";
        // 末边不通回首边，检查首边时不会从上游搜索到下一边。
        let revision = revision(ns, |module| {
            for (key, next) in [("a", Some("b")), ("b", Some("c")), ("c", None)] {
                let successors: Vec<_> = next.map(LaneEdgeReference::local).into_iter().collect();
                module
                    .add_lane_edge(LaneEdgeInput {
                        lane_edge_key: key,
                        length_meters: 10.0,
                        speed_limit_meters_per_second: 10.0,
                        successors: &successors,
                    })
                    .unwrap();
            }
        });
        let seeds: Vec<_> = (0..3).map(LaneEdgeOrdinal::from_raw).collect();
        let blocked = assert_candidates_cover_blockers(&revision, ns, &["a", "b", "c"], &seeds);
        assert!(blocked > 100, "{blocked}");
    }

    #[test]
    fn candidates_cover_blockers_across_a_junction() {
        let ns = "runtime-fixture-policy";
        let revision = revision(ns, |module| {
            crate::kernel::placement_admission_tests::add_signal_corridor(
                module,
                laneflow_static_contract::SignalAspect::Green,
            );
        });
        let keys = ["entry", "middle", "exit"];
        let mut world = install_dt(std::sync::Arc::clone(&revision), 100);
        let route = register_named(&mut world, ns, &keys);
        let seeds = world.route_edges(route).unwrap().to_vec();
        let blocked = assert_candidates_cover_blockers(&revision, ns, &keys, &seeds);
        assert!(blocked > 50, "{blocked}");
    }
}
